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

use marquee_core::jobs::target_search_dedup_key;
use marquee_core::{
    CreateVersionTargetInput, EnqueueJobRequest, EpisodeDetailView, EpisodeListFilter,
    EpisodeSyncSummary, EpisodeView, EvaluateRoutingInput, ExternalIdView, GenreView,
    JOB_LIBRARY_RESCAN, JOB_TARGET_SEARCH, MediaAliasView, MediaCatalogFilter, MediaCreditView,
    MediaItemDetail, MediaItemSummary, MovieDetailsView, SeasonWithEpisodesView,
    SeriesDetailsView, UpdateMediaItemInput, UpsertAliasInput, UpsertEpisodeInput,
    UpsertMovieInput, UpsertSeasonInput, UpsertSeriesInput,
};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::{
    CollectionId, EpisodeId, EpisodeOrdering, ExternalIdProvider, GenreId, LibraryId, MediaFileId,
    MediaItemId, MediaType, MinimumAvailability, MonitorPreset, PersonId, QualityProfileId,
    QueueClass, RootFolderId, SeasonId, SeriesType, SourceKind, TagId, VersionTargetId,
};

use super::targets::{DeleteTargetQuery, VersionTargetDetailResponse};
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
pub struct MediaRatingResponse {
    pub source: marquee_domain::RatingSource,
    pub score: f64,
    pub normalized_score: i32,
    pub votes: Option<i32>,
    pub url: Option<String>,
    pub fetched_at: DateTime<Utc>,
}

impl From<marquee_core::MediaRatingView> for MediaRatingResponse {
    fn from(v: marquee_core::MediaRatingView) -> Self {
        Self {
            source: v.source,
            score: v.score,
            normalized_score: v.normalized_score,
            votes: v.votes,
            url: v.url,
            fetched_at: v.fetched_at,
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
    pub ratings: Vec<MediaRatingResponse>,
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
            ratings: v.ratings.into_iter().map(Into::into).collect(),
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
    pub content_rating: Option<String>,
    pub genre: Option<String>,
    pub collection_id: Option<i64>,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub library_id: Option<i64>,
    pub tag_id: Option<i64>,
    pub monitored: Option<bool>,
    pub has_file: Option<bool>,
    /// Sort column: `title` (default), `year`, `created_at`, `updated_at`, `tmdb_rating`, `imdb_rating`
    pub sort_by: Option<String>,
    /// Sort direction: `asc` (default) or `desc`
    pub sort_dir: Option<String>,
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
    validate_query_text_opt(
        "content_rating",
        q.content_rating.as_deref(),
        MAX_QUERY_TEXT_CHARS,
    )?;
    validate_query_text_opt("genre", q.genre.as_deref(), MAX_QUERY_TEXT_CHARS)?;
    validate_query_text_opt("imdb_id", q.imdb_id.as_deref(), 32)?;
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
                content_rating: q.content_rating,
                genre: q.genre,
                collection_id: q.collection_id.map(CollectionId::new),
                tmdb_id: q.tmdb_id,
                tvdb_id: q.tvdb_id,
                imdb_id: q.imdb_id,
                library_id: q.library_id.map(LibraryId::new),
                tag_id: q.tag_id.map(TagId::new),
                monitored: q.monitored,
                has_file: q.has_file,
                sort_by: q.sort_by,
                sort_dir: q.sort_dir,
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

#[derive(Debug, Deserialize, IntoParams)]
pub struct ListEpisodesQuery {
    pub media_item_id: Option<i64>,
    pub version_target_id: Option<i64>,
    pub season_number: Option<i32>,
    pub monitored: Option<bool>,
    pub has_file: Option<bool>,
    pub air_date_from: Option<String>,
    pub air_date_to: Option<String>,
    pub page: Option<u64>,
    pub page_size: Option<u64>,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct GetEpisodeQuery {
    pub version_target_id: Option<i64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct EpisodeDetailResponse {
    pub id: EpisodeId,
    pub media_item_id: MediaItemId,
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
    pub version_target_id: Option<VersionTargetId>,
    pub monitored: Option<bool>,
    pub has_file: Option<bool>,
    pub cutoff_met: Option<bool>,
    pub media_file_id: Option<MediaFileId>,
}

impl From<EpisodeDetailView> for EpisodeDetailResponse {
    fn from(v: EpisodeDetailView) -> Self {
        Self {
            id: v.id,
            media_item_id: v.media_item_id,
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
            version_target_id: v.version_target_id,
            monitored: v.monitored,
            has_file: v.has_file,
            cutoff_met: v.cutoff_met,
            media_file_id: v.media_file_id,
        }
    }
}

#[utoipa::path(
    get,
    path = "/episodes",
    tag = "Media",
    params(ListEpisodesQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated episodes", body = Paginated<EpisodeDetailResponse>)
    )
)]
async fn list_episodes(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<ListEpisodesQuery>,
) -> Result<Json<Paginated<EpisodeDetailResponse>>, ApiError> {
    principal.require_permission("library.view")?;
    let page = PageRequest {
        page: q.page,
        page_size: q.page_size,
    };
    let res = state
        .runtime
        .catalog
        .list_episodes(
            EpisodeListFilter {
                media_item_id: q.media_item_id.map(MediaItemId::new),
                version_target_id: q.version_target_id.map(VersionTargetId::new),
                season_number: q.season_number,
                monitored: q.monitored,
                has_file: q.has_file,
                air_date_from: q.air_date_from,
                air_date_to: q.air_date_to,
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
    get,
    path = "/episodes/{id}",
    tag = "Media",
    params(
        ("id" = EpisodeId, Path, description = "Episode ID"),
        GetEpisodeQuery
    ),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Episode detail", body = EpisodeDetailResponse),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn get_episode(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
    Query(q): Query<GetEpisodeQuery>,
) -> Result<Json<EpisodeDetailResponse>, ApiError> {
    principal.require_permission("library.view")?;
    let ep = state
        .runtime
        .catalog
        .get_episode(
            EpisodeId::new(id),
            q.version_target_id.map(VersionTargetId::new),
        )
        .await?;
    Ok(Json(ep.into()))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct RequestMediaBody {
    pub media_type: MediaType,
    pub title: String,
    pub year: Option<i32>,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    /// Optional explicit library ID; if omitted, Marquee evaluates routing rules or picks the default library for `media_type`.
    pub library_id: Option<LibraryId>,
    pub root_folder_id: Option<RootFolderId>,
    pub quality_profile_id: Option<QualityProfileId>,
    pub label: Option<String>,
    pub folder_path: Option<String>,
    #[serde(default = "default_true")]
    pub monitored: bool,
    #[serde(default)]
    pub monitor_preset: Option<MonitorPreset>,
    #[serde(default)]
    pub minimum_availability: Option<MinimumAvailability>,
    #[serde(default = "default_true")]
    pub use_season_folders: bool,
    #[serde(default)]
    pub tag_ids: Vec<TagId>,
    #[serde(default)]
    pub search_on_add: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RequestMediaResponse {
    pub media_item: MediaItemDetailResponse,
    pub target: VersionTargetDetailResponse,
    pub search_job_id: Option<marquee_domain::JobId>,
}

#[utoipa::path(
    post,
    path = "/media/request",
    tag = "Media",
    request_body = RequestMediaBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Media item and version target created atomically", body = RequestMediaResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope)
    )
)]
async fn request_media(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Json(body): Json<RequestMediaBody>,
) -> Result<(StatusCode, Json<RequestMediaResponse>), ApiError> {
    principal.require_permission("library.manage")?;
    if body.search_on_add {
        principal.require_permission("queue.manage")?;
    }
    validate_overview_opt("overview", body.overview.as_deref())?;
    validate_image_url_opt("poster_url", body.poster_url.as_deref())?;
    validate_image_url_opt("backdrop_url", body.backdrop_url.as_deref())?;

    let mut external_ids = Vec::new();
    if let Some(tid) = body.tmdb_id {
        let provider = match body.media_type {
            MediaType::Movie => ExternalIdProvider::TmdbMovie,
            MediaType::Series | MediaType::Anime => ExternalIdProvider::TmdbTv,
        };
        external_ids.push((provider, tid.to_string()));
    }
    if let Some(tvdb) = body.tvdb_id {
        external_ids.push((ExternalIdProvider::Tvdb, tvdb.to_string()));
    }
    if let Some(ref imdb) = body.imdb_id
        && !imdb.trim().is_empty()
    {
        external_ids.push((ExternalIdProvider::Imdb, imdb.trim().to_string()));
    }

    let media_item = match body.media_type {
        MediaType::Movie => {
            state
                .runtime
                .catalog
                .upsert_movie(UpsertMovieInput {
                    title: body.title.clone(),
                    year: body.year,
                    overview: body.overview.clone(),
                    status: None,
                    poster_url: body.poster_url.clone(),
                    backdrop_url: body.backdrop_url.clone(),
                    runtime_mins: None,
                    content_rating: None,
                    original_language: None,
                    in_cinemas_date: None,
                    digital_release_date: None,
                    physical_release_date: None,
                    collection_id: None,
                    external_ids,
                    aliases: Vec::new(),
                    genres: Vec::new(),
                    synced_now: false,
                })
                .await?
        }
        MediaType::Series | MediaType::Anime => {
            state
                .runtime
                .catalog
                .upsert_series(UpsertSeriesInput {
                    media_type: body.media_type,
                    title: body.title.clone(),
                    year: body.year,
                    overview: body.overview.clone(),
                    status: None,
                    poster_url: body.poster_url.clone(),
                    backdrop_url: body.backdrop_url.clone(),
                    runtime_mins: None,
                    content_rating: None,
                    original_language: None,
                    series_type: if body.media_type == MediaType::Anime {
                        SeriesType::Anime
                    } else {
                        SeriesType::Standard
                    },
                    broadcast_type: None,
                    network_name: None,
                    episode_ordering: EpisodeOrdering::TmdbAired,
                    tmdb_episode_group_id: None,
                    external_ids,
                    aliases: Vec::new(),
                    genres: Vec::new(),
                    synced_now: false,
                })
                .await?
        }
    };

    // Resolve target library: explicit -> routing rules -> first library matching media_type.
    let libs = state.runtime.libraries.list().await?;
    let mut routed_root_folder_id = None;
    let mut routed_label = None;
    let mut routed_by_rule_id = None;
    let chosen_lib_id = if let Some(explicit) = body.library_id {
        explicit
    } else {
        let routed_output = state
            .runtime
            .routing
            .evaluate_for_context(EvaluateRoutingInput {
                stage: marquee_domain::RoutingStage::Add,
                media_type: body.media_type,
                media_item_id: Some(media_item.id),
                moving_target_id: None,
                tag_ids: body.tag_ids.clone(),
                genre_ids: media_item.genres.iter().map(|g| g.id).collect(),
                quality_profile_id: body.quality_profile_id,
                has_file: false,
                file_resolution: None,
                file_hdr_format: None,
                content_rating: media_item.content_rating.clone(),
                original_language: media_item.original_language.clone(),
                edition: None,
                proposed_folder_path: body.folder_path.clone(),
                proposed_label: body.label.clone(),
            })
            .await
            .ok();
        let routed = if let Some(out) = routed_output
            && let Some(lib_id) = out.evaluation.target_library_id
        {
            routed_root_folder_id = out.evaluation.target_root_folder_id;
            routed_label = out.resolved_label;
            routed_by_rule_id = out.evaluation.matched_rule_id;
            Some(lib_id)
        } else {
            None
        };
        routed
            .or_else(|| {
                libs.iter()
                    .find(|l| l.media_type == body.media_type && l.enabled)
                    .map(|l| l.id)
            })
            .or_else(|| libs.first().map(|l| l.id))
            .ok_or_else(|| {
                ApiError::BadRequest(
                    "No library is configured; create a library or pass library_id".to_string(),
                )
            })?
    };

    let lib = state.runtime.libraries.get(chosen_lib_id).await?;
    let root_folder_id = body
        .root_folder_id
        .or_else(|| {
            routed_root_folder_id.filter(|rf_id| lib.root_folders.iter().any(|rf| rf.id == *rf_id))
        })
        .or_else(|| {
            lib.root_folders
                .iter()
                .find(|rf| rf.is_default)
                .or_else(|| lib.root_folders.first())
                .map(|rf| rf.id)
        })
        .ok_or_else(|| {
            ApiError::BadRequest(format!(
                "Library '{}' has no root folders configured",
                lib.name
            ))
        })?;

    let folder_path = body.folder_path.unwrap_or_else(|| {
        let safe_title: String = media_item
            .title
            .chars()
            .filter(|c| !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
            .collect();
        match media_item.year {
            Some(y) => format!("{} ({y})", safe_title.trim()),
            None => safe_title.trim().to_string(),
        }
    });

    let target = state
        .runtime
        .targets
        .create_target_with_routing(
            CreateVersionTargetInput {
                media_item_id: media_item.id,
                library_id: chosen_lib_id,
                root_folder_id,
                label: body
                    .label
                    .or(routed_label)
                    .unwrap_or_else(|| "Default".to_string()),
                folder_path,
                quality_profile_id: body.quality_profile_id.or(lib.default_quality_profile_id),
                monitored: body.monitored,
                monitor_preset: body.monitor_preset.unwrap_or(MonitorPreset::All),
                edition: None,
                preferred_language: None,
                minimum_availability: body
                    .minimum_availability
                    .unwrap_or(MinimumAvailability::Released),
                use_season_folders: body.use_season_folders,
                source_kind: SourceKind::Manual,
                tag_ids: body.tag_ids,
                inherit_library_defaults: true,
            },
            marquee_domain::RoutingMode::Auto,
            routed_by_rule_id,
        )
        .await?;

    let mut search_job_id = None;
    if body.search_on_add {
        let tid = target.summary.id;
        if let Ok(enqueued) = state
            .runtime
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: JOB_TARGET_SEARCH.to_string(),
                queue_class: QueueClass::ExternalApi,
                dedup_key: Some(target_search_dedup_key(tid.as_i64())),
                priority: 10,
                payload: json!({ "version_target_id": tid.as_i64() }),
                max_attempts: 1,
                created_by_user_id: Some(principal.user_id),
            })
            .await
        {
            search_job_id = Some(enqueued.job_id);
        }
    }

    state
        .record_audit(
            Some(principal.user_id),
            "media.requested",
            None,
            &ctx,
            json!({
                "media_item_id": media_item.id.as_i64(),
                "version_target_id": target.summary.id.as_i64(),
                "library_id": chosen_lib_id.as_i64(),
                "search_on_add": body.search_on_add,
            }),
        )
        .await;

    Ok((
        StatusCode::CREATED,
        Json(RequestMediaResponse {
            media_item: media_item.into(),
            target: target.into(),
            search_job_id,
        }),
    ))
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_media))
        .routes(routes!(request_media))
        .routes(routes!(upsert_movie))
        .routes(routes!(upsert_series))
        .routes(routes!(list_genres))
        .routes(routes!(get_media_item, update_media_item, delete_media_item))
        .routes(routes!(sync_media_episodes))
        .routes(routes!(rescan_media_item))
        .routes(routes!(list_episodes))
        .routes(routes!(get_episode))
}
