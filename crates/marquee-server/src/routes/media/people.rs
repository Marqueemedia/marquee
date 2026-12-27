//! People search, library credits, and filmography HTTP routes (`/people/*`).
//!
//! Delegates local + TMDB person search, library people listings, and cross-referenced person detail
//! views to `marquee-core::read_models`.
//! Invariants: search/library listing require `library.view`; person detail allows `library.view` or `requests.create`.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, Query, State},
};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{
    LocalPersonSummaryView, PersonCreditItemView, PersonDetailView, PersonSearchResultView,
};
use marquee_domain::{LibraryId, MediaItemId, MediaType, PersonId};

use super::{MAX_QUERY_TEXT_CHARS, validate_positive_id_opt, validate_query_text_opt};
use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{RequireDiscoverView, RequireLibraryView, ServerState};

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PersonSearchParams {
    /// Person name query (actor, director, writer, composer, etc.)
    pub q: String,
    /// Max number of results (1-50, default 12)
    pub limit: Option<u64>,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct LibraryPeopleParams {
    /// Optional library scope
    pub library_id: Option<i64>,
    /// Optional name substring filter
    pub search: Option<String>,
    /// Max number of results (1-100, default 40)
    pub limit: Option<u64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PersonSearchResultResponse {
    pub tmdb_id: i32,
    pub person_id: Option<PersonId>,
    pub name: String,
    pub profile_url: Option<String>,
    pub known_for_department: Option<String>,
    pub known_for_titles: Vec<String>,
    pub library_count: u64,
    pub popularity: f64,
}

impl From<PersonSearchResultView> for PersonSearchResultResponse {
    fn from(v: PersonSearchResultView) -> Self {
        Self {
            tmdb_id: v.tmdb_id,
            person_id: v.person_id,
            name: v.name,
            profile_url: v.profile_url,
            known_for_department: v.known_for_department,
            known_for_titles: v.known_for_titles,
            library_count: v.library_count,
            popularity: v.popularity,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct LocalPersonSummaryResponse {
    pub id: PersonId,
    pub tmdb_id: i32,
    pub name: String,
    pub profile_url: Option<String>,
    pub known_for_department: Option<String>,
    pub media_count: u64,
}

impl From<LocalPersonSummaryView> for LocalPersonSummaryResponse {
    fn from(v: LocalPersonSummaryView) -> Self {
        Self {
            id: v.id,
            tmdb_id: v.tmdb_id,
            name: v.name,
            profile_url: v.profile_url,
            known_for_department: v.known_for_department,
            media_count: v.media_count,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PersonCreditItemResponse {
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

impl From<PersonCreditItemView> for PersonCreditItemResponse {
    fn from(v: PersonCreditItemView) -> Self {
        Self {
            tmdb_id: v.tmdb_id,
            media_type: v.media_type,
            title: v.title,
            year: v.year,
            release_date: v.release_date,
            overview: v.overview,
            poster_url: v.poster_url,
            credit_type: v.credit_type,
            character_name: v.character_name,
            department: v.department,
            job: v.job,
            vote_average: v.vote_average,
            popularity: v.popularity,
            in_library: v.in_library,
            media_item_id: v.media_item_id,
            library_id: v.library_id,
            best_resolution: v.best_resolution,
            best_hdr: v.best_hdr,
            cutoff_met: v.cutoff_met,
            monitored: v.monitored,
            has_file: v.has_file,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PersonDetailResponse {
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
    pub credits: Vec<PersonCreditItemResponse>,
}

impl From<PersonDetailView> for PersonDetailResponse {
    fn from(v: PersonDetailView) -> Self {
        Self {
            tmdb_id: v.tmdb_id,
            person_id: v.person_id,
            imdb_id: v.imdb_id,
            name: v.name,
            biography: v.biography,
            birthday: v.birthday,
            deathday: v.deathday,
            place_of_birth: v.place_of_birth,
            known_for_department: v.known_for_department,
            profile_url: v.profile_url,
            in_library_count: v.in_library_count,
            total_credits_count: v.total_credits_count,
            credits: v.credits.into_iter().map(Into::into).collect(),
        }
    }
}

#[utoipa::path(
    get,
    path = "/people/search",
    tag = "People",
    params(PersonSearchParams),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Matching people across local libraries and TMDB", body = [PersonSearchResultResponse]),
        (status = 400, description = "Invalid query", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn search_people(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(principal): RequireLibraryView,
    Query(params): Query<PersonSearchParams>,
) -> Result<Json<Vec<PersonSearchResultResponse>>, ApiError> {
    state
        .check_interactive_rate_limit("people.search", principal.user_id)
        .await?;
    validate_query_text_opt("q", Some(&params.q), MAX_QUERY_TEXT_CHARS)?;
    let rows = state
        .runtime
        .read_models
        .search_people(&params.q, params.limit.unwrap_or(12))
        .await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    get,
    path = "/people/library",
    tag = "People",
    params(LibraryPeopleParams),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "People credited in local libraries", body = [LocalPersonSummaryResponse]),
        (status = 400, description = "Invalid query", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn list_library_people(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(principal): RequireLibraryView,
    Query(params): Query<LibraryPeopleParams>,
) -> Result<Json<Vec<LocalPersonSummaryResponse>>, ApiError> {
    state
        .check_interactive_rate_limit("people.library", principal.user_id)
        .await?;
    validate_query_text_opt("search", params.search.as_deref(), MAX_QUERY_TEXT_CHARS)?;
    if let Some(lib_id) = params.library_id
        && lib_id <= 0
    {
        return Err(ApiError::validation(
            "library_id",
            "library_id must be a positive integer",
        ));
    }
    let rows = state
        .runtime
        .read_models
        .list_library_people(
            params.library_id.map(LibraryId::new),
            params.search.as_deref(),
            params.limit.unwrap_or(40),
        )
        .await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    get,
    path = "/people/{tmdb_id}",
    tag = "People",
    params(("tmdb_id" = i32, Path, description = "TMDB Person ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Person biography and filmography cross-referenced with local libraries", body = PersonDetailResponse),
        (status = 400, description = "Invalid TMDB person ID", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Person not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn get_person_detail(
    State(state): State<Arc<ServerState>>,
    RequireDiscoverView(principal): RequireDiscoverView,
    Path(tmdb_id): Path<i32>,
) -> Result<Json<PersonDetailResponse>, ApiError> {
    state
        .check_interactive_rate_limit("people.detail", principal.user_id)
        .await?;
    validate_positive_id_opt("tmdb_id", Some(tmdb_id))?;
    let can_view_library = principal.has_permission("library.view");
    let detail = state
        .runtime
        .read_models
        .get_person_detail_for_actor(tmdb_id, can_view_library)
        .await?;
    Ok(Json(detail.into()))
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(search_people))
        .routes(routes!(list_library_people))
        .routes(routes!(get_person_detail))
}
