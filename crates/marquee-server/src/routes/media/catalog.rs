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
    EnqueueJobRequest, EpisodeSyncSummary, EpisodeView, ExternalIdView, GenreView,
    JOB_LIBRARY_RESCAN, MediaAliasView, MediaCatalogFilter, MediaCreditView, MediaItemDetail,
    MediaItemSummary, MovieDetailsView, SeasonWithEpisodesView, SeriesDetailsView,
    UpdateMediaItemInput, UpsertAliasInput, UpsertEpisodeInput, UpsertMovieInput,
    UpsertSeasonInput, UpsertSeriesInput,
};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::{
    CollectionId, EpisodeId, EpisodeOrdering, ExternalIdProvider, GenreId, MediaItemId, MediaType,
    PersonId, QueueClass, SeasonId, SeriesType,
};

use super::targets::DeleteTargetQuery;
use super::{
    MAX_QUERY_TEXT_CHARS, default_true, deserialize_double_option, validate_image_url_opt,
    validate_overview_opt, validate_query_text_opt,
};
use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AuthUser, ServerState};
use crate::proxy::RequestContext;
use crate::routes::jobs::AsyncJobAcceptedResponse;

fn default_series_type() -> SeriesType {
    SeriesType::Standard
}

fn default_episode_ordering() -> EpisodeOrdering {
    EpisodeOrdering::TmdbAired
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ExternalIdDto {
    pub provider: ExternalIdProvider,
    pub external_id: String,
}

impl From<ExternalIdView> for ExternalIdDto {
    fn from(v: ExternalIdView) -> Self {
        Self {
            provider: v.provider,
            external_id: v.external_id,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct MediaAliasDto {
    pub alias: String,
    pub language: Option<String>,
    pub source: String,
}

impl From<MediaAliasView> for MediaAliasDto {
    fn from(v: MediaAliasView) -> Self {
        Self {
            alias: v.alias,
            language: v.language,
            source: v.source,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct GenreResponse {
    pub id: GenreId,
    pub name: String,
}

impl From<GenreView> for GenreResponse {
    fn from(v: GenreView) -> Self {
        Self {
            id: v.id,
            name: v.name,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MediaCreditResponse {
    pub person_id: PersonId,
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

impl From<MediaCreditView> for MediaCreditResponse {
    fn from(v: MediaCreditView) -> Self {
        Self {
            person_id: v.person_id,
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
pub struct MovieDetailsResponse {
    pub in_cinemas_date: Option<String>,
    pub digital_release_date: Option<String>,
    pub physical_release_date: Option<String>,
}

impl From<MovieDetailsView> for MovieDetailsResponse {
    fn from(v: MovieDetailsView) -> Self {
        Self {
            in_cinemas_date: v.in_cinemas_date,
            digital_release_date: v.digital_release_date,
            physical_release_date: v.physical_release_date,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SeriesDetailsResponse {
    pub series_type: SeriesType,
    pub broadcast_type: Option<String>,
    pub network_name: Option<String>,
    pub episode_ordering: EpisodeOrdering,
    pub tmdb_episode_group_id: Option<String>,
}

impl From<SeriesDetailsView> for SeriesDetailsResponse {
    fn from(v: SeriesDetailsView) -> Self {
        Self {
            series_type: v.series_type,
            broadcast_type: v.broadcast_type,
            network_name: v.network_name,
            episode_ordering: v.episode_ordering,
            tmdb_episode_group_id: v.tmdb_episode_group_id,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct EpisodeResponse {
    pub id: EpisodeId,
    pub season_id: SeasonId,
    pub season_number: i32,
    pub episode_number: i32,
    pub absolute_number: Option<i32>,
    pub scene_season_number: Option<i32>,
    pub scene_episode_number: Option<i32>,
    pub scene_absolute_number: Option<i32>,
    pub title: Option<String>,
    pub overview: Option<String>,
    pub air_date: Option<String>,
    pub air_timestamp: Option<DateTime<Utc>>,
    pub runtime_mins: Option<i32>,
}

impl From<EpisodeView> for EpisodeResponse {
    fn from(v: EpisodeView) -> Self {
        Self {
            id: v.id,
            season_id: v.season_id,
            season_number: v.season_number,
            episode_number: v.episode_number,
            absolute_number: v.absolute_number,
            scene_season_number: v.scene_season_number,
            scene_episode_number: v.scene_episode_number,
            scene_absolute_number: v.scene_absolute_number,
            title: v.title,
            overview: v.overview,
            air_date: v.air_date,
            air_timestamp: v.air_timestamp,
            runtime_mins: v.runtime_mins,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SeasonWithEpisodesResponse {
    pub id: SeasonId,
    pub season_number: i32,
    pub name: Option<String>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub air_date: Option<String>,
    pub episodes: Vec<EpisodeResponse>,
}

impl From<SeasonWithEpisodesView> for SeasonWithEpisodesResponse {
    fn from(v: SeasonWithEpisodesView) -> Self {
        Self {
            id: v.id,
            season_number: v.season_number,
            name: v.name,
            overview: v.overview,
            poster_url: v.poster_url,
            air_date: v.air_date,
            episodes: v.episodes.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MediaItemSummaryResponse {
    pub id: MediaItemId,
    pub media_type: MediaType,
    pub title: String,
    pub sort_title: String,
    pub year: Option<i32>,
    pub status: String,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub tmdb_rating: Option<f64>,
    pub tmdb_votes: Option<i32>,
    pub imdb_rating: Option<f64>,
    pub imdb_votes: Option<i32>,
    pub collection_id: Option<CollectionId>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<MediaItemSummary> for MediaItemSummaryResponse {
    fn from(v: MediaItemSummary) -> Self {
        Self {
            id: v.id,
            media_type: v.media_type,
            title: v.title,
            sort_title: v.sort_title,
            year: v.year,
            status: v.status,
            poster_url: v.poster_url,
            backdrop_url: v.backdrop_url,
            tmdb_rating: v.tmdb_rating,
            tmdb_votes: v.tmdb_votes,
            imdb_rating: v.imdb_rating,
            imdb_votes: v.imdb_votes,
            collection_id: v.collection_id,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MediaItemDetailResponse {
    pub id: MediaItemId,
    pub media_type: MediaType,
    pub title: String,
    pub sort_title: String,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub status: String,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub runtime_mins: Option<i32>,
    pub content_rating: Option<String>,
    pub tmdb_rating: Option<f64>,
    pub tmdb_votes: Option<i32>,
    pub imdb_rating: Option<f64>,
    pub imdb_votes: Option<i32>,
    pub original_language: Option<String>,
    pub collection_id: Option<CollectionId>,
    pub collection_name: Option<String>,
    pub last_metadata_sync_at: Option<DateTime<Utc>>,
    pub movie_details: Option<MovieDetailsResponse>,
    pub series_details: Option<SeriesDetailsResponse>,
    pub external_ids: Vec<ExternalIdDto>,
    pub aliases: Vec<MediaAliasDto>,
    pub genres: Vec<GenreResponse>,
    pub credits: Vec<MediaCreditResponse>,
    pub seasons: Vec<SeasonWithEpisodesResponse>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<MediaItemDetail> for MediaItemDetailResponse {
    fn from(v: MediaItemDetail) -> Self {
        Self {
            id: v.id,
            media_type: v.media_type,
            title: v.title,
            sort_title: v.sort_title,
            year: v.year,
            overview: v.overview,
            status: v.status,
            poster_url: v.poster_url,
            backdrop_url: v.backdrop_url,
            runtime_mins: v.runtime_mins,
            content_rating: v.content_rating,
            tmdb_rating: v.tmdb_rating,
            tmdb_votes: v.tmdb_votes,
            imdb_rating: v.imdb_rating,
            imdb_votes: v.imdb_votes,
            original_language: v.original_language,
            collection_id: v.collection_id,
            collection_name: v.collection_name,
            last_metadata_sync_at: v.last_metadata_sync_at,
            movie_details: v.movie_details.map(Into::into),
            series_details: v.series_details.map(Into::into),
            external_ids: v.external_ids.into_iter().map(Into::into).collect(),
            aliases: v.aliases.into_iter().map(Into::into).collect(),
            genres: v.genres.into_iter().map(Into::into).collect(),
            credits: v.credits.into_iter().map(Into::into).collect(),
            seasons: v.seasons.into_iter().map(Into::into).collect(),
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpsertMovieBody {
    pub title: String,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub status: Option<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub runtime_mins: Option<i32>,
    pub content_rating: Option<String>,
    pub tmdb_rating: Option<f64>,
    pub tmdb_votes: Option<i32>,
    pub imdb_rating: Option<f64>,
    pub imdb_votes: Option<i32>,
    pub original_language: Option<String>,
    pub collection_id: Option<CollectionId>,
    pub in_cinemas_date: Option<String>,
    pub digital_release_date: Option<String>,
    pub physical_release_date: Option<String>,
    #[serde(default)]
    pub external_ids: Vec<ExternalIdDto>,
    #[serde(default)]
    pub aliases: Vec<MediaAliasDto>,
    #[serde(default)]
    pub genres: Vec<String>,
    #[serde(default = "default_true")]
    pub synced_now: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpsertSeriesBody {
    pub media_type: MediaType,
    pub title: String,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub status: Option<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub runtime_mins: Option<i32>,
    pub content_rating: Option<String>,
    pub tmdb_rating: Option<f64>,
    pub tmdb_votes: Option<i32>,
    pub imdb_rating: Option<f64>,
    pub imdb_votes: Option<i32>,
    pub original_language: Option<String>,
    #[serde(default = "default_series_type")]
    pub series_type: SeriesType,
    pub broadcast_type: Option<String>,
    pub network_name: Option<String>,
    #[serde(default = "default_episode_ordering")]
    pub episode_ordering: EpisodeOrdering,
    pub tmdb_episode_group_id: Option<String>,
    #[serde(default)]
    pub external_ids: Vec<ExternalIdDto>,
    #[serde(default)]
    pub aliases: Vec<MediaAliasDto>,
    #[serde(default)]
    pub genres: Vec<String>,
    #[serde(default = "default_true")]
    pub synced_now: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateMediaItemBody {
    pub media_type: Option<MediaType>,
    pub title: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<i32>)]
    pub year: Option<Option<i32>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub overview: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub status: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub poster_url: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub backdrop_url: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<i32>)]
    pub runtime_mins: Option<Option<i32>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub content_rating: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub original_language: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub in_cinemas_date: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub digital_release_date: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub physical_release_date: Option<Option<String>>,
    pub series_type: Option<SeriesType>,
    pub episode_ordering: Option<EpisodeOrdering>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub tmdb_episode_group_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub network_name: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub broadcast_type: Option<Option<String>>,
    pub aliases: Option<Vec<MediaAliasDto>>,
    pub genres: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpsertEpisodeBody {
    pub episode_number: i32,
    pub absolute_number: Option<i32>,
    pub scene_season_number: Option<i32>,
    pub scene_episode_number: Option<i32>,
    pub scene_absolute_number: Option<i32>,
    pub title: Option<String>,
    pub overview: Option<String>,
    pub air_date: Option<String>,
    pub air_timestamp: Option<DateTime<Utc>>,
    pub runtime_mins: Option<i32>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpsertSeasonBody {
    pub season_number: i32,
    pub name: Option<String>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub air_date: Option<String>,
    #[serde(default)]
    pub episodes: Vec<UpsertEpisodeBody>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SyncEpisodesBody {
    pub seasons: Vec<UpsertSeasonBody>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct EpisodeSyncResponse {
    pub media_item_id: MediaItemId,
    pub seasons_upserted: usize,
    pub episodes_upserted: usize,
    pub target_episodes_added: usize,
    pub targets_recomputed: usize,
}

impl From<EpisodeSyncSummary> for EpisodeSyncResponse {
    fn from(s: EpisodeSyncSummary) -> Self {
        Self {
            media_item_id: s.media_item_id,
            seasons_upserted: s.seasons_upserted,
            episodes_upserted: s.episodes_upserted,
            target_episodes_added: s.target_episodes_added,
            targets_recomputed: s.targets_recomputed,
        }
    }
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct ListMediaQuery {
    pub media_type: Option<MediaType>,
    pub search: Option<String>,
    pub year: Option<i32>,
    pub genre: Option<String>,
    pub collection_id: Option<i64>,
    pub page: Option<u64>,
    pub page_size: Option<u64>,
}

#[utoipa::path(
    get,
    path = "/media",
    tag = "Media",
    params(ListMediaQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated catalog media items", body = Paginated<MediaItemSummaryResponse>)
    )
)]
async fn list_media(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<ListMediaQuery>,
) -> Result<Json<Paginated<MediaItemSummaryResponse>>, ApiError> {
    principal.require_permission("library.view")?;
    validate_query_text_opt("search", q.search.as_deref(), MAX_QUERY_TEXT_CHARS)?;
    validate_query_text_opt("genre", q.genre.as_deref(), MAX_QUERY_TEXT_CHARS)?;
    let page = PageRequest {
        page: q.page,
        page_size: q.page_size,
    };
    let res = state
        .runtime
        .catalog
        .list_items(
            MediaCatalogFilter {
                media_type: q.media_type,
                search: q.search,
                year: q.year,
                genre: q.genre,
                collection_id: q.collection_id.map(CollectionId::new),
            },
            page,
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
    post,
    path = "/media/movies",
    tag = "Media",
    request_body = UpsertMovieBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Movie upserted", body = MediaItemDetailResponse)
    )
)]
async fn upsert_movie(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(body): Json<UpsertMovieBody>,
) -> Result<(StatusCode, Json<MediaItemDetailResponse>), ApiError> {
    principal.require_permission("library.manage")?;
    if body.aliases.len() > 100 || body.genres.len() > 50 || body.external_ids.len() > 50 {
        return Err(ApiError::BadRequest(
            "aliases (max 100), genres (max 50), or external_ids (max 50) limit exceeded"
                .to_string(),
        ));
    }
    validate_overview_opt("overview", body.overview.as_deref())?;
    validate_image_url_opt("poster_url", body.poster_url.as_deref())?;
    validate_image_url_opt("backdrop_url", body.backdrop_url.as_deref())?;
    if body.runtime_mins.is_some_and(|r| r < 0) {
        return Err(ApiError::validation(
            "runtime_mins",
            "runtime_mins must be non-negative",
        ));
    }
    let item = state
        .runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: body.title,
            year: body.year,
            overview: body.overview,
            status: body.status,
            poster_url: body.poster_url,
            backdrop_url: body.backdrop_url,
            runtime_mins: body.runtime_mins,
            content_rating: body.content_rating,
            original_language: body.original_language,
            collection_id: body.collection_id,
            in_cinemas_date: body.in_cinemas_date,
            digital_release_date: body.digital_release_date,
            physical_release_date: body.physical_release_date,
            external_ids: body
                .external_ids
                .into_iter()
                .map(|e| (e.provider, e.external_id))
                .collect(),
            aliases: body
                .aliases
                .into_iter()
                .map(|a| UpsertAliasInput {
                    alias: a.alias,
                    language: a.language,
                    source: a.source,
                })
                .collect(),
            genres: body.genres,
            synced_now: body.synced_now,
        })
        .await?;
    Ok((StatusCode::CREATED, Json(item.into())))
}

#[utoipa::path(
    post,
    path = "/media/series",
    tag = "Media",
    request_body = UpsertSeriesBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Series/Anime upserted", body = MediaItemDetailResponse)
    )
)]
async fn upsert_series(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(body): Json<UpsertSeriesBody>,
) -> Result<(StatusCode, Json<MediaItemDetailResponse>), ApiError> {
    principal.require_permission("library.manage")?;
    if body.aliases.len() > 100 || body.genres.len() > 50 || body.external_ids.len() > 50 {
        return Err(ApiError::BadRequest(
            "aliases (max 100), genres (max 50), or external_ids (max 50) limit exceeded"
                .to_string(),
        ));
    }
    validate_overview_opt("overview", body.overview.as_deref())?;
    validate_image_url_opt("poster_url", body.poster_url.as_deref())?;
    validate_image_url_opt("backdrop_url", body.backdrop_url.as_deref())?;
    if body.runtime_mins.is_some_and(|r| r < 0) {
        return Err(ApiError::validation(
            "runtime_mins",
            "runtime_mins must be non-negative",
        ));
    }
    let item = state
        .runtime
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: body.media_type,
            title: body.title,
            year: body.year,
            overview: body.overview,
            status: body.status,
            poster_url: body.poster_url,
            backdrop_url: body.backdrop_url,
            runtime_mins: body.runtime_mins,
            content_rating: body.content_rating,
            original_language: body.original_language,
            series_type: body.series_type,
            broadcast_type: body.broadcast_type,
            network_name: body.network_name,
            episode_ordering: body.episode_ordering,
            tmdb_episode_group_id: body.tmdb_episode_group_id,
            external_ids: body
                .external_ids
                .into_iter()
                .map(|e| (e.provider, e.external_id))
                .collect(),
            aliases: body
                .aliases
                .into_iter()
                .map(|a| UpsertAliasInput {
                    alias: a.alias,
                    language: a.language,
                    source: a.source,
                })
                .collect(),
            genres: body.genres,
            synced_now: body.synced_now,
        })
        .await?;
    Ok((StatusCode::CREATED, Json(item.into())))
}

#[utoipa::path(
    get,
    path = "/media/genres",
    tag = "Media",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "List catalog genres", body = [GenreResponse])
    )
)]
async fn list_genres(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<GenreResponse>>, ApiError> {
    principal.require_permission("library.view")?;
    let genres = state.runtime.catalog.list_genres().await?;
    Ok(Json(genres.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    get,
    path = "/media/{id}",
    tag = "Media",
    params(("id" = MediaItemId, Path, description = "Media item ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Media item details", body = MediaItemDetailResponse),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn get_media_item(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<MediaItemDetailResponse>, ApiError> {
    principal.require_permission("library.view")?;
    let item = state
        .runtime
        .catalog
        .get_item(MediaItemId::new(id))
        .await?;
    Ok(Json(item.into()))
}

#[utoipa::path(
    patch,
    path = "/media/{id}",
    tag = "Media",
    params(("id" = MediaItemId, Path, description = "Media item ID")),
    request_body = UpdateMediaItemBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Media item updated", body = MediaItemDetailResponse),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn update_media_item(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<UpdateMediaItemBody>,
) -> Result<Json<MediaItemDetailResponse>, ApiError> {
    principal.require_permission("library.manage")?;
    if let Some(ref aliases) = body.aliases
        && aliases.len() > 100
    {
        return Err(ApiError::BadRequest(
            "aliases cannot exceed 100 entries".to_string(),
        ));
    }
    if let Some(ref genres) = body.genres
        && genres.len() > 50
    {
        return Err(ApiError::BadRequest(
            "genres cannot exceed 50 entries".to_string(),
        ));
    }
    if let Some(ref ov) = body.overview {
        validate_overview_opt("overview", ov.as_deref())?;
    }
    if let Some(ref p) = body.poster_url {
        validate_image_url_opt("poster_url", p.as_deref())?;
    }
    if let Some(ref b) = body.backdrop_url {
        validate_image_url_opt("backdrop_url", b.as_deref())?;
    }
    if matches!(body.runtime_mins, Some(Some(r)) if r < 0) {
        return Err(ApiError::validation(
            "runtime_mins",
            "runtime_mins must be non-negative",
        ));
    }
    let updated = state
        .runtime
        .catalog
        .update_media_item(
            MediaItemId::new(id),
            UpdateMediaItemInput {
                media_type: body.media_type,
                title: body.title,
                year: body.year,
                overview: body.overview,
                status: body.status,
                poster_url: body.poster_url,
                backdrop_url: body.backdrop_url,
                runtime_mins: body.runtime_mins,
                content_rating: body.content_rating,
                original_language: body.original_language,
                in_cinemas_date: body.in_cinemas_date,
                digital_release_date: body.digital_release_date,
                physical_release_date: body.physical_release_date,
                series_type: body.series_type,
                episode_ordering: body.episode_ordering,
                tmdb_episode_group_id: body.tmdb_episode_group_id,
                network_name: body.network_name,
                broadcast_type: body.broadcast_type,
                aliases: body.aliases.map(|list| {
                    list.into_iter()
                        .map(|a| UpsertAliasInput {
                            alias: a.alias,
                            language: a.language,
                            source: a.source,
                        })
                        .collect()
                }),
                genres: body.genres,
            },
        )
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/media/{id}",
    tag = "Media",
    params(
        ("id" = MediaItemId, Path, description = "Media item ID"),
        DeleteTargetQuery
    ),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Media item and all its version targets deleted"),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn delete_media_item(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
    Query(q): Query<DeleteTargetQuery>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("library.delete")?;
    state
        .runtime
        .targets
        .delete_media_item(
            MediaItemId::new(id),
            q.delete_files,
            q.add_import_exclusion,
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media.item_deleted",
            None,
            &ctx,
            json!({
                "media_item_id": id,
                "delete_files": q.delete_files,
                "add_import_exclusion": q.add_import_exclusion,
            }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/media/{id}/episodes/sync",
    tag = "Media",
    params(("id" = MediaItemId, Path, description = "Media item ID")),
    request_body = SyncEpisodesBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Seasons and episodes synchronized", body = EpisodeSyncResponse)
    )
)]
async fn sync_media_episodes(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<SyncEpisodesBody>,
) -> Result<Json<EpisodeSyncResponse>, ApiError> {
    principal.require_permission("library.manage")?;
    if body.seasons.len() > 200 {
        return Err(ApiError::BadRequest(
            "seasons cannot exceed 200 entries".to_string(),
        ));
    }
    let total_episodes: usize = body.seasons.iter().map(|s| s.episodes.len()).sum();
    if total_episodes > 5000 {
        return Err(ApiError::BadRequest(
            "total episodes cannot exceed 5000 entries".to_string(),
        ));
    }
    for s in &body.seasons {
        if s.season_number < 0 {
            return Err(ApiError::validation(
                "season_number",
                "season_number must be non-negative",
            ));
        }
        validate_overview_opt("overview", s.overview.as_deref())?;
        validate_image_url_opt("poster_url", s.poster_url.as_deref())?;
        for e in &s.episodes {
            if e.episode_number < 0 {
                return Err(ApiError::validation(
                    "episode_number",
                    "episode_number must be non-negative",
                ));
            }
            if e.runtime_mins.is_some_and(|r| r < 0) {
                return Err(ApiError::validation(
                    "runtime_mins",
                    "runtime_mins must be non-negative",
                ));
            }
            validate_overview_opt("overview", e.overview.as_deref())?;
        }
    }
    let seasons = body
        .seasons
        .into_iter()
        .map(|s| UpsertSeasonInput {
            season_number: s.season_number,
            name: s.name,
            overview: s.overview,
            poster_url: s.poster_url,
            air_date: s.air_date,
            episodes: s
                .episodes
                .into_iter()
                .map(|e| UpsertEpisodeInput {
                    episode_number: e.episode_number,
                    absolute_number: e.absolute_number,
                    scene_season_number: e.scene_season_number,
                    scene_episode_number: e.scene_episode_number,
                    scene_absolute_number: e.scene_absolute_number,
                    title: e.title,
                    overview: e.overview,
                    air_date: e.air_date,
                    air_timestamp: e.air_timestamp,
                    runtime_mins: e.runtime_mins,
                })
                .collect(),
        })
        .collect();
    let res = state
        .runtime
        .catalog
        .sync_seasons_and_episodes(MediaItemId::new(id), seasons, Some(&state.runtime.quality))
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    post,
    path = "/media/{id}/rescan",
    tag = "Media",
    params(("id" = MediaItemId, Path, description = "Media item ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 202, description = "Rescan job queued", body = AsyncJobAcceptedResponse),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn rescan_media_item(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("library.manage")?;
    let mid = MediaItemId::new(id);
    let _ = state.runtime.catalog.get_item(mid).await?;
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_LIBRARY_RESCAN.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some(format!("rescan:media:{id}")),
            priority: 5,
            payload: json!({ "media_item_id": mid }),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_media))
        .routes(routes!(upsert_movie))
        .routes(routes!(upsert_series))
        .routes(routes!(list_genres))
        .routes(routes!(get_media_item, update_media_item, delete_media_item))
        .routes(routes!(sync_media_episodes))
        .routes(routes!(rescan_media_item))
}
