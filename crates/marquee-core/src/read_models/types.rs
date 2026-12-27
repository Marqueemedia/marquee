//! Read-only query filters and view DTOs shared across `ReadModelService` projections.
//!
//! Owns structs/enums for dashboard summaries, virtual library rules, library browse queries/facets,
//! wanted pages, calendar entries, people credits, discover shelves, and media lookup results.
//! Does *not* own query execution (`read_models::{browse,calendar,dashboard,discover,lookup,people,wanted}`).
//! Invariants: pure serializable projection types with zero DB or write-side side effects.

use chrono::{DateTime, Utc};
use marquee_domain::{
    ActivityEventType, ActivityHistoryId, EpisodeId, GenreId, ImportListId, LibraryId, MediaItemId,
    MediaType, PersonId, QualityProfileId, RequestStatus, TagId, VersionTargetId, VirtualLibraryId,
    VirtualMediaType,
};
use marquee_integrations::metadata::TmdbDiscoverEntry;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DashboardRecentActivity {
    pub id: ActivityHistoryId,
    pub event_type: ActivityEventType,
    pub media_item_id: Option<MediaItemId>,
    pub version_target_id: Option<VersionTargetId>,
    pub title: Option<String>,
    pub quality_tier: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DashboardSummary {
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
    pub recent_activity: Vec<DashboardRecentActivity>,
    pub upcoming: Vec<CalendarEntryView>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VirtualLibraryRules {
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VirtualLibraryView {
    pub id: VirtualLibraryId,
    pub name: String,
    pub media_type: VirtualMediaType,
    pub rules: VirtualLibraryRules,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SaveVirtualLibraryInput {
    pub name: String,
    #[serde(default = "default_virtual_media_type")]
    pub media_type: VirtualMediaType,
    #[serde(default)]
    pub rules: VirtualLibraryRules,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_virtual_media_type() -> VirtualMediaType {
    VirtualMediaType::Any
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BrowseSortField {
    #[default]
    SortTitle,
    Year,
    Added,
    Size,
    Rating,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SortDirection {
    #[default]
    Asc,
    Desc,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct LibraryBrowseQuery {
    pub library_id: Option<LibraryId>,
    pub virtual_library_id: Option<VirtualLibraryId>,
    pub media_type: Option<MediaType>,
    pub search: Option<String>,
    pub monitored: Option<bool>,
    pub has_file: Option<bool>,
    pub has_versions: Option<bool>,
    pub cutoff_met: Option<bool>,
    pub wanted_missing: Option<bool>,
    pub wanted_cutoff: Option<bool>,
    pub status: Option<String>,
    pub genre_id: Option<GenreId>,
    pub person_id: Option<PersonId>,
    pub tag_id: Option<TagId>,
    pub quality_profile_id: Option<QualityProfileId>,
    pub resolution: Option<String>,
    pub hdr: Option<String>,
    pub content_rating: Option<String>,
    pub label: Option<String>,
    pub year_min: Option<i32>,
    pub year_max: Option<i32>,
    pub starts_with: Option<String>,
    #[serde(default)]
    pub sort_by: BrowseSortField,
    #[serde(default)]
    pub sort_dir: SortDirection,
    pub page: Option<u64>,
    pub page_size: Option<u64>,
    #[serde(default)]
    pub include_facets: bool,
    #[serde(default)]
    pub include_scrubber: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowseTargetCard {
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
    pub poster_rev: Option<String>,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FacetBucket {
    pub value: String,
    pub count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowseFacets {
    pub media_types: Vec<FacetBucket>,
    pub resolutions: Vec<FacetBucket>,
    pub hdr_formats: Vec<FacetBucket>,
    pub content_ratings: Vec<FacetBucket>,
    pub statuses: Vec<FacetBucket>,
    pub labels: Vec<FacetBucket>,
    pub monitored_count: u64,
    pub unmonitored_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScrubberBucket {
    pub letter: String,
    pub count: u64,
    pub offset: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryBrowseResponse {
    pub items: Vec<BrowseTargetCard>,
    pub total: u64,
    pub total_size_bytes: i64,
    pub missing_count: u64,
    pub page: u64,
    pub page_size: u64,
    pub has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub facets: Option<BrowseFacets>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scrubber: Option<Vec<ScrubberBucket>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct WantedFilter {
    pub library_id: Option<LibraryId>,
    pub media_type: Option<MediaType>,
    /// Optional multi-type filter (e.g., `[Series, Anime]` for Sonarr scope).
    #[serde(default)]
    pub media_types: Option<Vec<MediaType>>,
    #[serde(default)]
    pub include_unreleased: bool,
    pub page: Option<u64>,
    pub page_size: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WantedItemView {
    pub version_target_id: VersionTargetId,
    pub media_item_id: MediaItemId,
    pub library_id: LibraryId,
    pub media_type: MediaType,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub poster_rev: Option<String>,
    pub episode_id: Option<EpisodeId>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub episode_title: Option<String>,
    pub air_date: Option<String>,
    pub best_resolution: Option<String>,
    pub cutoff_met: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WantedPageResponse {
    pub items: Vec<WantedItemView>,
    pub total: u64,
    pub page: u64,
    pub page_size: u64,
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalendarEntryView {
    pub event_kind: String,
    pub date: String,
    pub media_item_id: MediaItemId,
    pub version_target_id: VersionTargetId,
    pub library_id: LibraryId,
    pub media_type: MediaType,
    pub title: String,
    pub poster_url: Option<String>,
    pub poster_rev: Option<String>,
    pub episode_id: Option<EpisodeId>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub episode_title: Option<String>,
    pub monitored: bool,
    pub has_file: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoverShelfCatalogEntry {
    pub id: String,
    pub label: String,
    pub builtin: bool,
    pub provider: Option<String>,
    pub import_list_id: Option<ImportListId>,
    pub owner_scope: Option<String>,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub item_count: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoverEntryView {
    #[serde(flatten)]
    pub entry: TmdbDiscoverEntry,
    pub in_library: bool,
    pub media_item_id: Option<MediaItemId>,
    #[serde(default)]
    pub in_watchlist: bool,
    #[serde(default)]
    pub request_status: Option<RequestStatus>,
    #[serde(default)]
    pub available_profile_ids: Vec<QualityProfileId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoverCreditView {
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoverSeasonSummaryView {
    pub season_number: i32,
    pub name: Option<String>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub air_date: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoverDetailView {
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
    pub seasons: Vec<DiscoverSeasonSummaryView>,
    pub credits: Vec<DiscoverCreditView>,
    pub in_library: bool,
    pub media_item_id: Option<MediaItemId>,
    pub in_watchlist: bool,
    pub request_status: Option<RequestStatus>,
    pub available_profile_ids: Vec<QualityProfileId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LookupResultView {
    pub media_type: MediaType,
    pub title: String,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub local_media_item_id: Option<MediaItemId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backdrop_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_mins: Option<i32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_rating: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub studio: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub youtube_trailer_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub popularity: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmdb_rating: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmdb_votes: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imdb_rating: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imdb_votes: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_cinemas_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digital_release_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physical_release_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub air_time: Option<String>,
}

impl Default for LookupResultView {
    fn default() -> Self {
        Self {
            media_type: MediaType::Movie,
            title: String::new(),
            year: None,
            overview: None,
            poster_url: None,
            tmdb_id: None,
            tvdb_id: None,
            imdb_id: None,
            local_media_item_id: None,
            original_title: None,
            backdrop_url: None,
            status: None,
            original_language: None,
            runtime_mins: None,
            genres: Vec::new(),
            content_rating: None,
            studio: None,
            youtube_trailer_id: None,
            popularity: None,
            tmdb_rating: None,
            tmdb_votes: None,
            imdb_rating: None,
            imdb_votes: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            air_time: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersonSearchResultView {
    pub tmdb_id: i32,
    pub person_id: Option<PersonId>,
    pub name: String,
    pub profile_url: Option<String>,
    pub known_for_department: Option<String>,
    pub known_for_titles: Vec<String>,
    pub library_count: u64,
    pub popularity: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalPersonSummaryView {
    pub id: PersonId,
    pub tmdb_id: i32,
    pub name: String,
    pub profile_url: Option<String>,
    pub known_for_department: Option<String>,
    pub media_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersonCreditItemView {
    pub tmdb_id: i32,
    pub media_type: MediaType,
    pub title: String,
    pub year: Option<i32>,
    pub release_date: Option<String>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    /// `"cast"` | `"crew"`
    pub credit_type: String,
    pub character_name: Option<String>,
    pub department: Option<String>,
    pub job: Option<String>,
    pub vote_average: Option<f64>,
    pub popularity: f64,
    pub in_library: bool,
    pub media_item_id: Option<MediaItemId>,
    pub library_id: Option<LibraryId>,
    pub best_resolution: Option<String>,
    pub best_hdr: Option<String>,
    pub cutoff_met: Option<bool>,
    pub monitored: Option<bool>,
    pub has_file: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersonDetailView {
    pub tmdb_id: i32,
    pub person_id: Option<PersonId>,
    pub imdb_id: Option<String>,
    pub name: String,
    pub biography: Option<String>,
    pub birthday: Option<String>,
    pub deathday: Option<String>,
    pub place_of_birth: Option<String>,
    pub known_for_department: Option<String>,
    pub profile_url: Option<String>,
    pub in_library_count: usize,
    pub total_credits_count: usize,
    pub credits: Vec<PersonCreditItemView>,
}

/// Enriched external TV metadata returned by [`super::ReadModelService::fetch_tv_lookup_enrichment`]
/// so protocol bridges (e.g. `marquee-arr-v3`) never touch raw metadata clients directly.
#[derive(Debug, Clone)]
pub struct TvLookupEnrichment {
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub status: String,
    pub network_name: Option<String>,
    pub runtime_mins: Option<i32>,
    pub genres: Vec<String>,
    pub season_numbers: Vec<i32>,
    pub original_title: Option<String>,
    pub backdrop_url: Option<String>,
    pub content_rating: Option<String>,
    pub original_language: Option<String>,
    pub air_time: Option<String>,
    pub tmdb_rating: Option<f64>,
    pub tmdb_votes: Option<i32>,
}
