//! Discover shelf catalog, shelf items, and title detail HTTP endpoints (`/discover/*`).
//!
//! Delegates multi-user Import List visibility, watchlist/request cross-referencing, and TMDB
//! detail fetching to `marquee-core::read_models`. Does *not* own request submission or list CRUD.
//! Invariants: requires `RequireDiscoverView` (`library.view || requests.create`) before
//! `Path`/`Query` extraction; rate-limited per user; strictly `ReadDb`.

use super::*;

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

#[derive(Debug, Serialize, ToSchema)]
pub struct DiscoverShelfCatalogEntryResponse {
    pub id: String,
    pub label: String,
    pub builtin: bool,
    pub provider: Option<String>,
    pub import_list_id: Option<marquee_domain::ImportListId>,
    pub owner_scope: Option<String>,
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
            owner_scope: v.owner_scope,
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
        (status = 200, description = "Available built-in and custom Discover shelves", body = [DiscoverShelfCatalogEntryResponse]),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_discover_shelves_catalog(
    State(state): State<Arc<ServerState>>,
    RequireDiscoverView(principal): RequireDiscoverView,
) -> Result<Json<Vec<DiscoverShelfCatalogEntryResponse>>, ApiError> {
    let items = state
        .runtime
        .read_models
        .list_discover_shelves_catalog_for_actor(&principal)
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
        (status = 400, description = "Invalid shelf name or TMDB API key not configured", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Discover shelf not found or hidden", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope),
        (status = 503, description = "Upstream TMDB service unavailable", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_discover_shelf(
    State(state): State<Arc<ServerState>>,
    RequireDiscoverView(principal): RequireDiscoverView,
    Query(params): Query<DiscoverQueryParams>,
) -> Result<Json<Vec<DiscoverEntryResponse>>, ApiError> {
    state
        .check_interactive_rate_limit("discover.shelf", principal.user_id)
        .await?;
    validate_opt_filter_text("shelf", params.shelf.as_deref())?;
    let shelf = params.shelf.as_deref().unwrap_or("trending");
    let page = params.page.unwrap_or(1);
    let entries = state
        .runtime
        .read_models
        .discover_shelf_for_actor(&principal, shelf, page)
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
        (status = 400, description = "Invalid media type, TMDB ID, or TMDB API key not configured", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope),
        (status = 503, description = "Upstream TMDB service unavailable", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_discover_detail(
    State(state): State<Arc<ServerState>>,
    RequireDiscoverView(principal): RequireDiscoverView,
    Path((media_type, tmdb_id)): Path<(String, i32)>,
) -> Result<Json<DiscoverDetailResponse>, ApiError> {
    state
        .check_interactive_rate_limit("discover.detail", principal.user_id)
        .await?;
    let detail = state
        .runtime
        .read_models
        .discover_detail_for_user(Some(principal.user_id), &media_type, tmdb_id)
        .await?;
    Ok(Json(detail.into()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TasteShelfKindResponse {
    BecauseYouWatched,
    MoreFromPerson,
    UnwatchedServerGems,
}

impl From<marquee_core::TasteShelfKind> for TasteShelfKindResponse {
    fn from(v: marquee_core::TasteShelfKind) -> Self {
        match v {
            marquee_core::TasteShelfKind::BecauseYouWatched => Self::BecauseYouWatched,
            marquee_core::TasteShelfKind::MoreFromPerson => Self::MoreFromPerson,
            marquee_core::TasteShelfKind::UnwatchedServerGems => Self::UnwatchedServerGems,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PersonalTasteShelfResponse {
    pub id: String,
    pub kind: TasteShelfKindResponse,
    pub title: String,
    pub subtitle: Option<String>,
    pub seed_media_item_id: Option<MediaItemId>,
    pub seed_person_id: Option<PersonId>,
    pub items: Vec<DiscoverEntryResponse>,
}

impl From<marquee_core::PersonalTasteShelfView> for PersonalTasteShelfResponse {
    fn from(v: marquee_core::PersonalTasteShelfView) -> Self {
        Self {
            id: v.id,
            kind: v.kind.into(),
            title: v.title,
            subtitle: v.subtitle,
            seed_media_item_id: v.seed_media_item_id,
            seed_person_id: v.seed_person_id,
            items: v.items.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PersonalTasteResponse {
    pub has_watch_history: bool,
    pub shelves: Vec<PersonalTasteShelfResponse>,
}

impl From<marquee_core::PersonalTasteResponseView> for PersonalTasteResponse {
    fn from(v: marquee_core::PersonalTasteResponseView) -> Self {
        Self {
            has_watch_history: v.has_watch_history,
            shelves: v.shelves.into_iter().map(Into::into).collect(),
        }
    }
}

#[utoipa::path(
    get,
    path = "/discover/taste",
    tag = "Discover",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Deterministic personalized Discover shelves for the current user", body = PersonalTasteResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_discover_taste(
    State(state): State<Arc<ServerState>>,
    RequireDiscoverView(principal): RequireDiscoverView,
) -> Result<Json<PersonalTasteResponse>, ApiError> {
    state
        .check_interactive_rate_limit("discover.taste", principal.user_id)
        .await?;
    let res = state
        .runtime
        .read_models
        .personal_taste_shelves_for_actor(&principal)
        .await?;
    Ok(Json(res.into()))
}

