use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{FromRequestParts, Path, Query, State},
    http::{StatusCode, header, request::Parts},
    response::IntoResponse,
};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use url::form_urlencoded;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{
    BrowseFacets, BrowseSortField, BrowseTargetCard, CalendarEntryView, DashboardRecentActivity,
    DashboardSummary, DiscoverCreditView, DiscoverDetailView, DiscoverEntryView,
    DiscoverSeasonSummaryView, FacetBucket, LibraryBrowseQuery, LibraryBrowseResponse,
    SaveVirtualLibraryInput, ScrubberBucket, SortDirection, VirtualLibraryRules,
    VirtualLibraryView, WantedFilter, WantedItemView, WantedPageResponse,
};
use marquee_domain::{
    ActivityEventType, ActivityHistoryId, EpisodeId, GenreId, LibraryId, MediaItemId, MediaType,
    PersonId, QualityProfileId, RequestStatus, TagId, VersionTargetId, VirtualLibraryId,
    VirtualMediaType,
};
use marquee_integrations::TmdbDiscoverEntry;

use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AuthUser, ServerState, SessionUser, check_failed_credential_rate_limit};
use crate::proxy::RequestContext;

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
pub struct CalendarEntryResponse {
    pub event_kind: String,
    pub date: String,
    pub media_item_id: MediaItemId,
    pub version_target_id: VersionTargetId,
    pub library_id: LibraryId,
    pub media_type: MediaType,
    pub title: String,
    pub poster_url: Option<String>,
    pub episode_id: Option<EpisodeId>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub episode_title: Option<String>,
    pub monitored: bool,
    pub has_file: bool,
}

impl From<CalendarEntryView> for CalendarEntryResponse {
    fn from(v: CalendarEntryView) -> Self {
        Self {
            event_kind: v.event_kind,
            date: v.date,
            media_item_id: v.media_item_id,
            version_target_id: v.version_target_id,
            library_id: v.library_id,
            media_type: v.media_type,
            title: v.title,
            poster_url: v.poster_url,
            episode_id: v.episode_id,
            season_number: v.season_number,
            episode_number: v.episode_number,
            episode_title: v.episode_title,
            monitored: v.monitored,
            has_file: v.has_file,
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

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct VirtualLibraryRulesDto {
    #[serde(default)]
    pub library_ids: Vec<LibraryId>,
    #[serde(default)]
    pub tag_ids: Vec<TagId>,
    #[serde(default)]
    pub genre_ids: Vec<GenreId>,
    #[serde(default)]
    pub quality_profile_ids: Vec<QualityProfileId>,
    #[serde(default)]
    pub monitored: Option<bool>,
    #[serde(default)]
    pub has_file: Option<bool>,
    #[serde(default)]
    pub cutoff_met: Option<bool>,
    #[serde(default)]
    pub resolutions: Vec<String>,
    #[serde(default)]
    pub hdr_formats: Vec<String>,
    #[serde(default)]
    pub content_ratings: Vec<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub year_min: Option<i32>,
    #[serde(default)]
    pub year_max: Option<i32>,
    #[serde(default)]
    pub search: Option<String>,
}

impl From<VirtualLibraryRules> for VirtualLibraryRulesDto {
    fn from(r: VirtualLibraryRules) -> Self {
        Self {
            library_ids: r.library_ids,
            tag_ids: r.tag_ids,
            genre_ids: r.genre_ids,
            quality_profile_ids: r.quality_profile_ids,
            monitored: r.monitored,
            has_file: r.has_file,
            cutoff_met: r.cutoff_met,
            resolutions: r.resolutions,
            hdr_formats: r.hdr_formats,
            content_ratings: r.content_ratings,
            status: r.status,
            year_min: r.year_min,
            year_max: r.year_max,
            search: r.search,
        }
    }
}

impl From<VirtualLibraryRulesDto> for VirtualLibraryRules {
    fn from(r: VirtualLibraryRulesDto) -> Self {
        Self {
            library_ids: r.library_ids,
            tag_ids: r.tag_ids,
            genre_ids: r.genre_ids,
            quality_profile_ids: r.quality_profile_ids,
            monitored: r.monitored,
            has_file: r.has_file,
            cutoff_met: r.cutoff_met,
            resolutions: r.resolutions,
            hdr_formats: r.hdr_formats,
            content_ratings: r.content_ratings,
            status: r.status,
            year_min: r.year_min,
            year_max: r.year_max,
            search: r.search,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct VirtualLibraryResponse {
    pub id: VirtualLibraryId,
    pub name: String,
    pub media_type: VirtualMediaType,
    pub rules: VirtualLibraryRulesDto,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<VirtualLibraryView> for VirtualLibraryResponse {
    fn from(v: VirtualLibraryView) -> Self {
        Self {
            id: v.id,
            name: v.name,
            media_type: v.media_type,
            rules: v.rules.into(),
            enabled: v.enabled,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

fn default_virtual_media_type() -> VirtualMediaType {
    VirtualMediaType::Any
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SaveVirtualLibraryBody {
    pub name: String,
    #[serde(default = "default_virtual_media_type")]
    pub media_type: VirtualMediaType,
    #[serde(default)]
    pub rules: VirtualLibraryRulesDto,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct BrowseQueryParams {
    pub library_id: Option<i64>,
    pub virtual_library_id: Option<i64>,
    pub media_type: Option<MediaType>,
    pub search: Option<String>,
    pub monitored: Option<bool>,
    pub has_file: Option<bool>,
    pub has_versions: Option<bool>,
    pub cutoff_met: Option<bool>,
    pub wanted_missing: Option<bool>,
    pub wanted_cutoff: Option<bool>,
    pub status: Option<String>,
    pub genre_id: Option<i64>,
    pub person_id: Option<i64>,
    pub tag_id: Option<i64>,
    pub quality_profile_id: Option<i64>,
    pub resolution: Option<String>,
    pub hdr: Option<String>,
    pub content_rating: Option<String>,
    pub label: Option<String>,
    pub year_min: Option<i32>,
    pub year_max: Option<i32>,
    pub starts_with: Option<String>,
    pub sort_by: Option<String>,
    pub sort_dir: Option<String>,
    pub page: Option<u64>,
    pub page_size: Option<u64>,
    #[serde(default)]
    pub include_facets: bool,
    #[serde(default)]
    pub include_scrubber: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BrowseTargetCardResponse {
    pub version_target_id: VersionTargetId,
    pub media_item_id: MediaItemId,
    pub library_id: LibraryId,
    pub media_type: MediaType,
    pub title: String,
    pub sort_title: String,
    pub year: Option<i32>,
    pub content_rating: Option<String>,
    pub tmdb_rating: Option<f64>,
    pub tmdb_votes: Option<i32>,
    pub imdb_rating: Option<f64>,
    pub imdb_votes: Option<i32>,
    pub status: String,
    pub poster_url: Option<String>,
    pub label: String,
    pub monitored: bool,
    pub quality_profile_id: Option<QualityProfileId>,
    pub file_count: i32,
    pub total_size_bytes: i64,
    pub monitored_episode_count: i32,
    pub available_episode_count: i32,
    pub missing_monitored_count: i32,
    pub best_resolution: Option<String>,
    pub best_hdr: Option<String>,
    pub cutoff_met: bool,
    pub created_at: DateTime<Utc>,
}

impl From<BrowseTargetCard> for BrowseTargetCardResponse {
    fn from(c: BrowseTargetCard) -> Self {
        Self {
            version_target_id: c.version_target_id,
            media_item_id: c.media_item_id,
            library_id: c.library_id,
            media_type: c.media_type,
            title: c.title,
            sort_title: c.sort_title,
            year: c.year,
            content_rating: c.content_rating,
            tmdb_rating: c.tmdb_rating,
            tmdb_votes: c.tmdb_votes,
            imdb_rating: c.imdb_rating,
            imdb_votes: c.imdb_votes,
            status: c.status,
            poster_url: c.poster_url,
            label: c.label,
            monitored: c.monitored,
            quality_profile_id: c.quality_profile_id,
            file_count: c.file_count,
            total_size_bytes: c.total_size_bytes,
            monitored_episode_count: c.monitored_episode_count,
            available_episode_count: c.available_episode_count,
            missing_monitored_count: c.missing_monitored_count,
            best_resolution: c.best_resolution,
            best_hdr: c.best_hdr,
            cutoff_met: c.cutoff_met,
            created_at: c.created_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct FacetBucketResponse {
    pub value: String,
    pub count: u64,
}

impl From<FacetBucket> for FacetBucketResponse {
    fn from(b: FacetBucket) -> Self {
        Self {
            value: b.value,
            count: b.count,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BrowseFacetsResponse {
    pub media_types: Vec<FacetBucketResponse>,
    pub resolutions: Vec<FacetBucketResponse>,
    pub hdr_formats: Vec<FacetBucketResponse>,
    pub content_ratings: Vec<FacetBucketResponse>,
    pub statuses: Vec<FacetBucketResponse>,
    pub labels: Vec<FacetBucketResponse>,
    pub monitored_count: u64,
    pub unmonitored_count: u64,
}

impl From<BrowseFacets> for BrowseFacetsResponse {
    fn from(f: BrowseFacets) -> Self {
        Self {
            media_types: f.media_types.into_iter().map(Into::into).collect(),
            resolutions: f.resolutions.into_iter().map(Into::into).collect(),
            hdr_formats: f.hdr_formats.into_iter().map(Into::into).collect(),
            content_ratings: f.content_ratings.into_iter().map(Into::into).collect(),
            statuses: f.statuses.into_iter().map(Into::into).collect(),
            labels: f.labels.into_iter().map(Into::into).collect(),
            monitored_count: f.monitored_count,
            unmonitored_count: f.unmonitored_count,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ScrubberBucketResponse {
    pub letter: String,
    pub count: u64,
    pub offset: u64,
}

impl From<ScrubberBucket> for ScrubberBucketResponse {
    fn from(s: ScrubberBucket) -> Self {
        Self {
            letter: s.letter,
            count: s.count,
            offset: s.offset,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct LibraryBrowsePageResponse {
    pub items: Vec<BrowseTargetCardResponse>,
    pub total: u64,
    pub total_size_bytes: i64,
    pub missing_count: u64,
    pub page: u64,
    pub page_size: u64,
    pub has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub facets: Option<BrowseFacetsResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scrubber: Option<Vec<ScrubberBucketResponse>>,
}

impl From<LibraryBrowseResponse> for LibraryBrowsePageResponse {
    fn from(r: LibraryBrowseResponse) -> Self {
        Self {
            items: r.items.into_iter().map(Into::into).collect(),
            total: r.total,
            total_size_bytes: r.total_size_bytes,
            missing_count: r.missing_count,
            page: r.page,
            page_size: r.page_size,
            has_more: r.has_more,
            facets: r.facets.map(Into::into),
            scrubber: r
                .scrubber
                .map(|list| list.into_iter().map(Into::into).collect()),
        }
    }
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct WantedQueryParams {
    pub library_id: Option<i64>,
    pub media_type: Option<MediaType>,
    #[serde(default)]
    pub include_unreleased: bool,
    pub page: Option<u64>,
    pub page_size: Option<u64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct WantedItemResponse {
    pub version_target_id: VersionTargetId,
    pub media_item_id: MediaItemId,
    pub library_id: LibraryId,
    pub media_type: MediaType,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub episode_id: Option<EpisodeId>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub episode_title: Option<String>,
    pub air_date: Option<String>,
    pub best_resolution: Option<String>,
    pub cutoff_met: bool,
}

impl From<WantedItemView> for WantedItemResponse {
    fn from(v: WantedItemView) -> Self {
        Self {
            version_target_id: v.version_target_id,
            media_item_id: v.media_item_id,
            library_id: v.library_id,
            media_type: v.media_type,
            title: v.title,
            year: v.year,
            poster_url: v.poster_url,
            episode_id: v.episode_id,
            season_number: v.season_number,
            episode_number: v.episode_number,
            episode_title: v.episode_title,
            air_date: v.air_date,
            best_resolution: v.best_resolution,
            cutoff_met: v.cutoff_met,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct WantedListResponse {
    pub items: Vec<WantedItemResponse>,
    pub total: u64,
    pub page: u64,
    pub page_size: u64,
    pub has_more: bool,
}

impl From<WantedPageResponse> for WantedListResponse {
    fn from(p: WantedPageResponse) -> Self {
        Self {
            items: p.items.into_iter().map(Into::into).collect(),
            total: p.total,
            page: p.page,
            page_size: p.page_size,
            has_more: p.has_more,
        }
    }
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct CalendarQueryParams {
    /// Inclusive start date (`YYYY-MM-DD`). Defaults to today.
    pub start: Option<String>,
    /// Inclusive end date (`YYYY-MM-DD`). Defaults to `start + 30 days`.
    pub end: Option<String>,
    #[serde(default)]
    pub include_unmonitored: bool,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct CalendarIcsQueryParams {
    /// Inclusive start date (`YYYY-MM-DD`). Defaults to today.
    pub start: Option<String>,
    /// Inclusive end date (`YYYY-MM-DD`). Defaults to `start + 30 days`.
    pub end: Option<String>,
    #[serde(default)]
    pub include_unmonitored: bool,
    /// Optional dedicated rotatable calendar feed token for iCal subscriptions.
    pub token: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct CalendarFeedTokenStatusResponse {
    pub token: Option<String>,
}

impl std::fmt::Debug for CalendarFeedTokenStatusResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CalendarFeedTokenStatusResponse")
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

#[derive(Serialize, ToSchema)]
pub struct CalendarFeedTokenResponse {
    pub token: String,
}

impl std::fmt::Debug for CalendarFeedTokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CalendarFeedTokenResponse")
            .field("token", &"[REDACTED]")
            .finish()
    }
}

/// Authorizes `GET /api/v1/calendar/feed.ics` via either:
/// 1. `?token=<per_user_feed_token>` verified in constant time against `user_calendar_tokens`
///    and live user enabled + `calendar.view` status (F-09), OR
/// 2. Standard `AuthUser` (cookie / Bearer / X-Api-Key) with `calendar.view` permission.
struct CalendarFeedAccess;

impl FromRequestParts<Arc<ServerState>> for CalendarFeedAccess {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState>,
    ) -> Result<Self, Self::Rejection> {
        let query_token = parts.uri.query().and_then(|q| {
            form_urlencoded::parse(q.as_bytes())
                .find(|(k, _)| k.eq_ignore_ascii_case("token"))
                .map(|(_, v)| v.into_owned())
        });
        if let Some(raw_token) = query_token {
            let trimmed = raw_token.trim();
            if !trimmed.is_empty()
                && state
                    .runtime
                    .settings
                    .verify_user_calendar_feed_token(trimmed)
                    .await?
                    .is_some()
            {
                return Ok(Self);
            }
            let req_ctx = parts.extensions.get::<RequestContext>().cloned();
            let req_path = parts.uri.path().to_string();
            tracing::warn!(
                auth_source = "calendar_token",
                path = %req_path,
                "rejected invalid or revoked calendar feed token"
            );
            return Err(check_failed_credential_rate_limit(
                state,
                req_ctx.as_ref(),
                "calendar_token",
                &req_path,
                ApiError::Unauthorized("Invalid calendar feed token".to_string()),
            )
            .await);
        }

        let AuthUser(principal) = AuthUser::from_request_parts(parts, state).await?;
        principal.require_permission("calendar.view")?;
        Ok(Self)
    }
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct DiscoverQueryParams {
    /// Shelf name: `trending`, `digital`, `theaters`, `physical`, `upcoming`, `tv`.
    pub shelf: Option<String>,
    pub page: Option<u32>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DiscoverEntryResponse {
    #[serde(flatten)]
    pub entry: TmdbDiscoverEntry,
    pub in_library: bool,
    pub media_item_id: Option<MediaItemId>,
    pub in_watchlist: bool,
    pub request_status: Option<RequestStatus>,
    pub available_profile_ids: Vec<QualityProfileId>,
}

impl From<DiscoverEntryView> for DiscoverEntryResponse {
    fn from(v: DiscoverEntryView) -> Self {
        Self {
            entry: v.entry,
            in_library: v.in_library,
            media_item_id: v.media_item_id,
            in_watchlist: v.in_watchlist,
            request_status: v.request_status,
            available_profile_ids: v.available_profile_ids,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DiscoverCreditResponse {
    pub tmdb_person_id: i32,
    pub name: String,
    pub profile_url: Option<String>,
    /// `"cast"` or `"crew"`
    pub credit_type: String,
    pub department: Option<String>,
    pub job: Option<String>,
    pub character_name: Option<String>,
    pub billing_order: i32,
}

impl From<DiscoverCreditView> for DiscoverCreditResponse {
    fn from(v: DiscoverCreditView) -> Self {
        Self {
            tmdb_person_id: v.tmdb_person_id,
            name: v.name,
            profile_url: v.profile_url,
            credit_type: v.credit_type,
            department: v.department,
            job: v.job,
            character_name: v.character_name,
            billing_order: v.billing_order,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DiscoverSeasonSummaryResponse {
    pub season_number: i32,
    pub name: Option<String>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub air_date: Option<String>,
}

impl From<DiscoverSeasonSummaryView> for DiscoverSeasonSummaryResponse {
    fn from(v: DiscoverSeasonSummaryView) -> Self {
        Self {
            season_number: v.season_number,
            name: v.name,
            overview: v.overview,
            poster_url: v.poster_url,
            air_date: v.air_date,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DiscoverDetailResponse {
    pub tmdb_id: i32,
    pub media_type: MediaType,
    pub title: String,
    pub original_title: Option<String>,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub status: String,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub runtime_mins: Option<i32>,
    pub genres: Vec<String>,
    pub content_rating: Option<String>,
    pub tmdb_rating: Option<f64>,
    pub tmdb_votes: Option<i32>,
    pub imdb_id: Option<String>,
    pub tvdb_id: Option<i32>,
    pub original_language: Option<String>,
    pub network_name: Option<String>,
    pub in_cinemas_date: Option<String>,
    pub digital_release_date: Option<String>,
    pub physical_release_date: Option<String>,
    pub collection_tmdb_id: Option<i32>,
    pub collection_name: Option<String>,
    pub seasons: Vec<DiscoverSeasonSummaryResponse>,
    pub credits: Vec<DiscoverCreditResponse>,
    pub in_library: bool,
    pub media_item_id: Option<MediaItemId>,
    pub in_watchlist: bool,
    pub request_status: Option<RequestStatus>,
    pub available_profile_ids: Vec<QualityProfileId>,
}

impl From<DiscoverDetailView> for DiscoverDetailResponse {
    fn from(v: DiscoverDetailView) -> Self {
        Self {
            tmdb_id: v.tmdb_id,
            media_type: v.media_type,
            title: v.title,
            original_title: v.original_title,
            year: v.year,
            overview: v.overview,
            status: v.status,
            poster_url: v.poster_url,
            backdrop_url: v.backdrop_url,
            runtime_mins: v.runtime_mins,
            genres: v.genres,
            content_rating: v.content_rating,
            tmdb_rating: v.tmdb_rating,
            tmdb_votes: v.tmdb_votes,
            imdb_id: v.imdb_id,
            tvdb_id: v.tvdb_id,
            original_language: v.original_language,
            network_name: v.network_name,
            in_cinemas_date: v.in_cinemas_date,
            digital_release_date: v.digital_release_date,
            physical_release_date: v.physical_release_date,
            collection_tmdb_id: v.collection_tmdb_id,
            collection_name: v.collection_name,
            seasons: v.seasons.into_iter().map(Into::into).collect(),
            credits: v.credits.into_iter().map(Into::into).collect(),
            in_library: v.in_library,
            media_item_id: v.media_item_id,
            in_watchlist: v.in_watchlist,
            request_status: v.request_status,
            available_profile_ids: v.available_profile_ids,
        }
    }
}

const MAX_VL_LIST: usize = 200;
const MAX_FILTER_TEXT_LEN: usize = 256;

fn validate_opt_filter_text(field: &str, raw: Option<&str>) -> Result<(), ApiError> {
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

fn validate_virtual_library_body(body: &SaveVirtualLibraryBody) -> Result<(), ApiError> {
    if body.name.chars().any(char::is_control) || body.name.chars().count() > 128 {
        return Err(ApiError::validation(
            "name",
            "name must be at most 128 characters and contain no control characters",
        ));
    }
    for (field, len) in [
        ("rules.library_ids", body.rules.library_ids.len()),
        ("rules.tag_ids", body.rules.tag_ids.len()),
        ("rules.genre_ids", body.rules.genre_ids.len()),
        ("rules.quality_profile_ids", body.rules.quality_profile_ids.len()),
        ("rules.resolutions", body.rules.resolutions.len()),
        ("rules.hdr_formats", body.rules.hdr_formats.len()),
        ("rules.content_ratings", body.rules.content_ratings.len()),
    ] {
        if len > MAX_VL_LIST {
            return Err(ApiError::validation(
                field,
                format!("{field} must contain at most {MAX_VL_LIST} entries"),
            ));
        }
    }
    validate_opt_filter_text("rules.status", body.rules.status.as_deref())?;
    validate_opt_filter_text("rules.search", body.rules.search.as_deref())?;
    Ok(())
}

fn parse_calendar_range(params: &CalendarQueryParams) -> Result<(NaiveDate, NaiveDate), ApiError> {
    let today = Utc::now().date_naive();
    let start = match params.start.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => NaiveDate::parse_from_str(s, "%Y-%m-%d")
            .map_err(|_| ApiError::BadRequest("Invalid start date (expected YYYY-MM-DD)".into()))?,
        None => today,
    };
    let end = match params.end.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => NaiveDate::parse_from_str(s, "%Y-%m-%d")
            .map_err(|_| ApiError::BadRequest("Invalid end date (expected YYYY-MM-DD)".into()))?,
        None => start
            .checked_add_days(chrono::Days::new(30))
            .ok_or_else(|| ApiError::BadRequest("start date is out of supported range".into()))?,
    };
    if end < start {
        return Err(ApiError::BadRequest("end date must be on or after start date".into()));
    }
    if (end - start).num_days() > 366 {
        return Err(ApiError::BadRequest("Calendar date range cannot exceed 366 days".into()));
    }
    Ok((start, end))
}

#[utoipa::path(
    get,
    path = "/dashboard",
    tag = "Dashboard",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Dashboard overview counts, activity, and upcoming calendar", body = DashboardResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope)
    )
)]
async fn get_dashboard(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<DashboardResponse>, ApiError> {
    principal.require_permission("library.view")?;
    let mut dash = state.runtime.read_models.dashboard().await?;
    if !principal.has_permission("calendar.view") {
        dash.upcoming.clear();
    }
    if !principal.has_permission("queue.view") {
        dash.active_downloads = 0;
    }
    Ok(Json(dash.into()))
}

#[utoipa::path(
    get,
    path = "/libraries/browse",
    tag = "Libraries",
    params(BrowseQueryParams),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated library browse cards with optional facets and scrubber", body = LibraryBrowsePageResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope)
    )
)]
async fn browse_libraries(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(params): Query<BrowseQueryParams>,
) -> Result<Json<LibraryBrowsePageResponse>, ApiError> {
    principal.require_permission("library.view")?;
    validate_opt_filter_text("search", params.search.as_deref())?;
    validate_opt_filter_text("status", params.status.as_deref())?;
    validate_opt_filter_text("resolution", params.resolution.as_deref())?;
    validate_opt_filter_text("hdr", params.hdr.as_deref())?;
    validate_opt_filter_text("content_rating", params.content_rating.as_deref())?;
    validate_opt_filter_text("label", params.label.as_deref())?;
    validate_opt_filter_text("starts_with", params.starts_with.as_deref())?;
    let sort_by = match params.sort_by.as_deref() {
        Some("year") => BrowseSortField::Year,
        Some("added") | Some("created_at") => BrowseSortField::Added,
        Some("size") | Some("total_size_bytes") => BrowseSortField::Size,
        Some("rating") => BrowseSortField::Rating,
        _ => BrowseSortField::SortTitle,
    };
    let sort_dir = match params.sort_dir.as_deref() {
        Some("desc") | Some("DESC") => SortDirection::Desc,
        _ => SortDirection::Asc,
    };
    let res = state
        .runtime
        .read_models
        .browse(LibraryBrowseQuery {
            library_id: params.library_id.map(LibraryId::new),
            virtual_library_id: params.virtual_library_id.map(VirtualLibraryId::new),
            media_type: params.media_type,
            search: params.search,
            monitored: params.monitored,
            has_file: params.has_file,
            has_versions: params.has_versions,
            cutoff_met: params.cutoff_met,
            wanted_missing: params.wanted_missing,
            wanted_cutoff: params.wanted_cutoff,
            status: params.status,
            genre_id: params.genre_id.map(GenreId::new),
            person_id: params.person_id.map(PersonId::new),
            tag_id: params.tag_id.map(TagId::new),
            quality_profile_id: params.quality_profile_id.map(QualityProfileId::new),
            resolution: params.resolution,
            hdr: params.hdr,
            content_rating: params.content_rating,
            label: params.label,
            year_min: params.year_min,
            year_max: params.year_max,
            starts_with: params.starts_with,
            sort_by,
            sort_dir,
            page: params.page,
            page_size: params.page_size,
            include_facets: params.include_facets,
            include_scrubber: params.include_scrubber,
        })
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    get,
    path = "/libraries/virtual",
    tag = "Libraries",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "List virtual libraries", body = [VirtualLibraryResponse])
    )
)]
async fn list_virtual_libraries(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<VirtualLibraryResponse>>, ApiError> {
    principal.require_permission("library.view")?;
    let rows = state.runtime.read_models.list_virtual_libraries().await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/libraries/virtual",
    tag = "Libraries",
    request_body = SaveVirtualLibraryBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Virtual library created", body = VirtualLibraryResponse),
        (status = 409, description = "Conflict", body = ErrorEnvelope)
    )
)]
async fn create_virtual_library(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(body): Json<SaveVirtualLibraryBody>,
) -> Result<(StatusCode, Json<VirtualLibraryResponse>), ApiError> {
    principal.require_permission("library.manage")?;
    validate_virtual_library_body(&body)?;
    let saved = state
        .runtime
        .read_models
        .create_virtual_library(SaveVirtualLibraryInput {
            name: body.name,
            media_type: body.media_type,
            rules: body.rules.into(),
            enabled: body.enabled,
        })
        .await?;
    Ok((StatusCode::CREATED, Json(saved.into())))
}

#[utoipa::path(
    get,
    path = "/libraries/virtual/{id}",
    tag = "Libraries",
    params(("id" = VirtualLibraryId, Path, description = "Virtual library ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Virtual library details", body = VirtualLibraryResponse),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn get_virtual_library(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<VirtualLibraryResponse>, ApiError> {
    principal.require_permission("library.view")?;
    let vl = state
        .runtime
        .read_models
        .get_virtual_library(VirtualLibraryId::new(id))
        .await?;
    Ok(Json(vl.into()))
}

#[utoipa::path(
    patch,
    path = "/libraries/virtual/{id}",
    tag = "Libraries",
    params(("id" = VirtualLibraryId, Path, description = "Virtual library ID")),
    request_body = SaveVirtualLibraryBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Virtual library updated", body = VirtualLibraryResponse),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn update_virtual_library(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<SaveVirtualLibraryBody>,
) -> Result<Json<VirtualLibraryResponse>, ApiError> {
    principal.require_permission("library.manage")?;
    validate_virtual_library_body(&body)?;
    let updated = state
        .runtime
        .read_models
        .update_virtual_library(
            VirtualLibraryId::new(id),
            SaveVirtualLibraryInput {
                name: body.name,
                media_type: body.media_type,
                rules: body.rules.into(),
                enabled: body.enabled,
            },
        )
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/libraries/virtual/{id}",
    tag = "Libraries",
    params(("id" = VirtualLibraryId, Path, description = "Virtual library ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Virtual library deleted"),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn delete_virtual_library(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("library.manage")?;
    state
        .runtime
        .read_models
        .delete_virtual_library(VirtualLibraryId::new(id))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    get,
    path = "/wanted/missing",
    tag = "Wanted",
    params(WantedQueryParams),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated missing monitored movies and episodes", body = WantedListResponse)
    )
)]
async fn wanted_missing(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(params): Query<WantedQueryParams>,
) -> Result<Json<WantedListResponse>, ApiError> {
    principal.require_permission("library.view")?;
    let res = state
        .runtime
        .read_models
        .wanted_missing(WantedFilter {
            library_id: params.library_id.map(LibraryId::new),
            media_type: params.media_type,
            media_types: None,
            include_unreleased: params.include_unreleased,
            page: params.page,
            page_size: params.page_size,
        })
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    get,
    path = "/wanted/cutoff",
    tag = "Wanted",
    params(WantedQueryParams),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated cutoff-unmet movies and episodes", body = WantedListResponse)
    )
)]
async fn wanted_cutoff(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(params): Query<WantedQueryParams>,
) -> Result<Json<WantedListResponse>, ApiError> {
    principal.require_permission("library.view")?;
    let res = state
        .runtime
        .read_models
        .wanted_cutoff(WantedFilter {
            library_id: params.library_id.map(LibraryId::new),
            media_type: params.media_type,
            media_types: None,
            include_unreleased: params.include_unreleased,
            page: params.page,
            page_size: params.page_size,
        })
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    get,
    path = "/calendar",
    tag = "Calendar",
    params(CalendarQueryParams),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Calendar events in date range", body = [CalendarEntryResponse])
    )
)]
async fn get_calendar(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(params): Query<CalendarQueryParams>,
) -> Result<Json<Vec<CalendarEntryResponse>>, ApiError> {
    principal.require_permission("calendar.view")?;
    let (start, end) = parse_calendar_range(&params)?;
    let entries = state
        .runtime
        .read_models
        .calendar(start, end, params.include_unmonitored)
        .await?;
    Ok(Json(entries.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    get,
    path = "/calendar/feed-token",
    tag = "Calendar",
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Current user's personal calendar iCal feed token (null if not yet generated)", body = CalendarFeedTokenStatusResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive session and calendar.view permission", body = ErrorEnvelope)
    )
)]
async fn get_calendar_feed_token(
    State(state): State<Arc<ServerState>>,
    SessionUser(principal): SessionUser,
) -> Result<Json<CalendarFeedTokenStatusResponse>, ApiError> {
    principal.require_permission("calendar.view")?;
    let token = state
        .runtime
        .settings
        .get_user_calendar_feed_token(principal.user_id)
        .await?;
    Ok(Json(CalendarFeedTokenStatusResponse { token }))
}

#[utoipa::path(
    post,
    path = "/calendar/feed-token/rotate",
    tag = "Calendar",
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Minted or rotated personal calendar iCal feed token", body = CalendarFeedTokenResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive session with calendar.view permission", body = ErrorEnvelope)
    )
)]
async fn rotate_calendar_feed_token(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionUser(principal): SessionUser,
) -> Result<Json<CalendarFeedTokenResponse>, ApiError> {
    principal.require_permission("calendar.view")?;
    let token = state
        .runtime
        .settings
        .rotate_user_calendar_feed_token(principal.user_id)
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "calendar.feed_token_rotated",
            None,
            &ctx,
            json!({ "user_id": principal.user_id.to_string() }),
        )
        .await;
    Ok(Json(CalendarFeedTokenResponse { token }))
}

#[utoipa::path(
    get,
    path = "/calendar/feed.ics",
    tag = "Calendar",
    params(CalendarIcsQueryParams),
    security((), ("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "RFC 5545 iCalendar feed", content_type = "text/calendar", body = String),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope)
    )
)]
async fn get_calendar_ics(
    State(state): State<Arc<ServerState>>,
    _auth: CalendarFeedAccess,
    Query(params): Query<CalendarIcsQueryParams>,
) -> Result<impl IntoResponse, ApiError> {
    let (start, end) = parse_calendar_range(&CalendarQueryParams {
        start: params.start,
        end: params.end,
        include_unmonitored: params.include_unmonitored,
    })?;
    let ics = state
        .runtime
        .read_models
        .calendar_ics(start, end, params.include_unmonitored)
        .await?;
    Ok((
        [(header::CONTENT_TYPE, "text/calendar; charset=utf-8")],
        ics,
    ))
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DiscoverShelfCatalogEntryResponse {
    pub id: String,
    pub label: String,
    pub builtin: bool,
    pub provider: Option<String>,
    pub import_list_id: Option<marquee_domain::ImportListId>,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub item_count: Option<i32>,
}

impl From<marquee_core::DiscoverShelfCatalogEntry> for DiscoverShelfCatalogEntryResponse {
    fn from(v: marquee_core::DiscoverShelfCatalogEntry) -> Self {
        Self {
            id: v.id,
            label: v.label,
            builtin: v.builtin,
            provider: v.provider,
            import_list_id: v.import_list_id,
            last_synced_at: v.last_synced_at,
            item_count: v.item_count,
        }
    }
}

#[utoipa::path(
    get,
    path = "/discover/shelves/catalog",
    tag = "Discover",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Available built-in and custom Discover shelves", body = [DiscoverShelfCatalogEntryResponse])
    )
)]
async fn get_discover_shelves_catalog(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<DiscoverShelfCatalogEntryResponse>>, ApiError> {
    if !principal.has_permission("library.view") && !principal.has_permission("requests.create") {
        principal.require_permission("library.view")?;
    }
    let items = state
        .runtime
        .read_models
        .list_discover_shelves_catalog()
        .await?;
    Ok(Json(items.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    get,
    path = "/discover/shelves",
    tag = "Discover",
    params(DiscoverQueryParams),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "TMDB discover shelf cross-referenced against local library", body = [DiscoverEntryResponse]),
        (status = 400, description = "TMDB API key not configured", body = ErrorEnvelope)
    )
)]
async fn get_discover_shelf(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(params): Query<DiscoverQueryParams>,
) -> Result<Json<Vec<DiscoverEntryResponse>>, ApiError> {
    if !principal.has_permission("library.view") && !principal.has_permission("requests.create") {
        principal.require_permission("library.view")?;
    }
    let shelf = params.shelf.as_deref().unwrap_or("trending");
    let page = params.page.unwrap_or(1);
    let entries = state
        .runtime
        .read_models
        .discover_shelf_for_user(Some(principal.user_id), shelf, page)
        .await?;
    Ok(Json(entries.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    get,
    path = "/discover/{media_type}/{tmdb_id}",
    tag = "Discover",
    params(
        ("media_type" = String, Path, description = "Media type: `movie` or `series` (`tv`)"),
        ("tmdb_id" = i32, Path, description = "TMDB title ID")
    ),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Rich TMDB title details cross-referenced against local library, watchlist, and user requests", body = DiscoverDetailResponse),
        (status = 400, description = "Invalid media type, TMDB ID, or TMDB API key not configured", body = ErrorEnvelope)
    )
)]
async fn get_discover_detail(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path((media_type, tmdb_id)): Path<(String, i32)>,
) -> Result<Json<DiscoverDetailResponse>, ApiError> {
    if !principal.has_permission("library.view") && !principal.has_permission("requests.create") {
        principal.require_permission("library.view")?;
    }
    let detail = state
        .runtime
        .read_models
        .discover_detail_for_user(Some(principal.user_id), &media_type, tmdb_id)
        .await?;
    Ok(Json(detail.into()))
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(get_dashboard))
        .routes(routes!(browse_libraries))
        .routes(routes!(list_virtual_libraries, create_virtual_library))
        .routes(routes!(
            get_virtual_library,
            update_virtual_library,
            delete_virtual_library
        ))
        .routes(routes!(wanted_missing))
        .routes(routes!(wanted_cutoff))
        .routes(routes!(get_calendar))
        .routes(routes!(get_calendar_feed_token))
        .routes(routes!(rotate_calendar_feed_token))
        .routes(routes!(get_calendar_ics))
        .routes(routes!(get_discover_shelves_catalog))
        .routes(routes!(get_discover_shelf))
        .routes(routes!(get_discover_detail))
}
