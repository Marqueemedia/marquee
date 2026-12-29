//! Library browse HTTP endpoint (`GET /libraries/browse`) and response DTOs.
//!
//! Owns query-param validation and projection from `ReadModelService::browse`. Does *not* own
//! filter SQL compilation (`marquee-core::read_models::browse`) or virtual library CRUD.
//! Invariants: requires `library.view` before `Query` parsing; read-only (`ReadDb`) and rate-limited.

use super::*;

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
    #[serde(skip_serializing_if = "Option::is_none")]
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
            poster_rev: c.poster_rev,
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


#[utoipa::path(
    get,
    path = "/libraries/browse",
    tag = "Libraries",
    params(BrowseQueryParams),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated library browse cards with optional facets and scrubber", body = LibraryBrowsePageResponse),
        (status = 400, description = "Invalid filter or pagination parameter", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Virtual library not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn browse_libraries(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(principal): RequireLibraryView,
    Query(params): Query<BrowseQueryParams>,
) -> Result<Json<LibraryBrowsePageResponse>, ApiError> {
    state
        .check_interactive_rate_limit("libraries.browse", principal.user_id)
        .await?;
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

