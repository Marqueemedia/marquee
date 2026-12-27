//! External metadata lookup and anime ID cross-mapping HTTP routes (`/media/lookup`, `/media/anime-mappings`).
//!
//! Delegates movie/series/anime lookup to `marquee-core::read_models` and Fribb anime ID mapping
//! queries to `marquee-core::catalog`.
//! Invariants: accessible to `AuthUser` callers holding either `library.view` or `requests.create`.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Query, State},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{AnimeMappingQuery, AnimeMappingView, LookupResultView};
use marquee_domain::{AnimeMappingId, MediaItemId, MediaType};

use super::{MAX_QUERY_TEXT_CHARS, validate_positive_id_opt, validate_query_text_opt};
use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{RequireDiscoverView, ServerState};

#[derive(Debug, Deserialize, IntoParams)]
pub struct AnimeMappingQueryParams {
    pub anilist_id: Option<i32>,
    pub anidb_id: Option<i32>,
    pub mal_id: Option<i32>,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AnimeMappingResponse {
    pub id: AnimeMappingId,
    pub anilist_id: Option<i32>,
    pub anidb_id: Option<i32>,
    pub mal_id: Option<i32>,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub media_type: String,
    pub season_tmdb: Option<i32>,
    pub season_tvdb: Option<i32>,
    pub source: String,
    pub updated_at: DateTime<Utc>,
}

impl From<AnimeMappingView> for AnimeMappingResponse {
    fn from(v: AnimeMappingView) -> Self {
        Self {
            id: v.id,
            anilist_id: v.anilist_id,
            anidb_id: v.anidb_id,
            mal_id: v.mal_id,
            tmdb_id: v.tmdb_id,
            tvdb_id: v.tvdb_id,
            imdb_id: v.imdb_id,
            media_type: v.media_type,
            season_tmdb: v.season_tmdb,
            season_tvdb: v.season_tvdb,
            source: v.source,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct MediaLookupParams {
    /// Free-text title search
    pub term: Option<String>,
    /// `movie` (default), `series`, or `anime`
    pub media_type: Option<MediaType>,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MediaLookupResult {
    pub media_type: MediaType,
    pub title: String,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    /// Present when the title already exists in the local catalog
    pub local_media_item_id: Option<MediaItemId>,
}

impl From<LookupResultView> for MediaLookupResult {
    fn from(v: LookupResultView) -> Self {
        Self {
            media_type: v.media_type,
            title: v.title,
            year: v.year,
            overview: v.overview,
            poster_url: v.poster_url,
            tmdb_id: v.tmdb_id,
            tvdb_id: v.tvdb_id,
            imdb_id: v.imdb_id,
            local_media_item_id: v.local_media_item_id,
        }
    }
}

#[utoipa::path(
    get,
    path = "/media/lookup",
    tag = "Media",
    params(MediaLookupParams),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Local catalog + TMDB lookup results", body = [MediaLookupResult]),
        (status = 400, description = "Invalid query", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn lookup_media(
    State(state): State<Arc<ServerState>>,
    RequireDiscoverView(principal): RequireDiscoverView,
    Query(q): Query<MediaLookupParams>,
) -> Result<Json<Vec<MediaLookupResult>>, ApiError> {
    state
        .check_interactive_rate_limit("media.lookup", principal.user_id)
        .await?;
    validate_query_text_opt("term", q.term.as_deref(), MAX_QUERY_TEXT_CHARS)?;
    validate_query_text_opt("imdb_id", q.imdb_id.as_deref(), 64)?;
    validate_positive_id_opt("tmdb_id", q.tmdb_id)?;
    validate_positive_id_opt("tvdb_id", q.tvdb_id)?;
    let term = q.term.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let results = match q.media_type.unwrap_or(MediaType::Movie) {
        MediaType::Movie => {
            state
                .runtime
                .read_models
                .lookup_movies(term, q.tmdb_id, q.imdb_id.as_deref())
                .await?
        }
        other => {
            let mut rows = state
                .runtime
                .read_models
                .lookup_series(term, q.tvdb_id, q.tmdb_id, q.imdb_id.as_deref())
                .await?;
            if other == MediaType::Anime {
                for row in &mut rows {
                    if row.local_media_item_id.is_none() {
                        row.media_type = MediaType::Anime;
                    }
                }
            }
            rows
        }
    };
    Ok(Json(results.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    get,
    path = "/media/anime-mappings",
    tag = "Media",
    params(AnimeMappingQueryParams),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Lookup Fribb anime ID cross-mappings", body = [AnimeMappingResponse]),
        (status = 400, description = "Invalid query", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn lookup_anime_mappings(
    State(state): State<Arc<ServerState>>,
    RequireDiscoverView(principal): RequireDiscoverView,
    Query(q): Query<AnimeMappingQueryParams>,
) -> Result<Json<Vec<AnimeMappingResponse>>, ApiError> {
    state
        .check_interactive_rate_limit("media.anime_mappings", principal.user_id)
        .await?;
    validate_positive_id_opt("anilist_id", q.anilist_id)?;
    validate_positive_id_opt("anidb_id", q.anidb_id)?;
    validate_positive_id_opt("mal_id", q.mal_id)?;
    validate_positive_id_opt("tmdb_id", q.tmdb_id)?;
    validate_positive_id_opt("tvdb_id", q.tvdb_id)?;
    validate_query_text_opt("imdb_id", q.imdb_id.as_deref(), 64)?;
    let rows = state
        .runtime
        .catalog
        .lookup_anime_mappings(AnimeMappingQuery {
            anilist_id: q.anilist_id,
            anidb_id: q.anidb_id,
            mal_id: q.mal_id,
            tmdb_id: q.tmdb_id,
            tvdb_id: q.tvdb_id,
            imdb_id: q.imdb_id,
        })
        .await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(lookup_media))
        .routes(routes!(lookup_anime_mappings))
}
