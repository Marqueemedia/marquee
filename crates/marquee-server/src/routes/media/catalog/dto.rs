//! OpenAPI (`utoipa::ToSchema`) DTOs for `/api/v1/media` catalog endpoints.
//!
//! Owns request/response payload structs and `From` conversions from `marquee-core` catalog views.
//! Does *not* contain Axum route handlers (`handlers`, `request_media`) or domain logic.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use marquee_core::{
    EpisodeDetailView, EpisodeSyncSummary, EpisodeView, ExternalIdView, GenreView, MediaAliasView,
    MediaCreditView, MediaItemDetail, MediaItemSummary, MovieDetailsView, SeasonWithEpisodesView,
    SeriesDetailsView,
};
use marquee_domain::{
    CollectionId, EpisodeId, EpisodeOrdering, ExternalIdProvider, GenreId, LibraryId, MediaFileId,
    MediaItemId, MediaType, MinimumAvailability, MonitorNewItems, MonitorPreset, PersonId,
    QualityProfileId, RootFolderId, SeasonId, SeriesType, TagId, VersionTargetId,
};

use super::super::targets::VersionTargetDetailResponse;
use super::super::{default_true, deserialize_double_option};

fn default_series_type() -> SeriesType {
    SeriesType::Standard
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub studio: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub popularity: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub youtube_trailer_id: Option<String>,
}

impl From<MovieDetailsView> for MovieDetailsResponse {
    fn from(v: MovieDetailsView) -> Self {
        Self {
            in_cinemas_date: v.in_cinemas_date,
            digital_release_date: v.digital_release_date,
            physical_release_date: v.physical_release_date,
            studio: v.studio,
            popularity: v.popularity,
            youtube_trailer_id: v.youtube_trailer_id,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SeriesDetailsResponse {
    pub series_type: SeriesType,
    pub broadcast_type: Option<String>,
    pub network_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub air_time: Option<String>,
    pub episode_ordering: EpisodeOrdering,
    pub tmdb_episode_group_id: Option<String>,
}

impl From<SeriesDetailsView> for SeriesDetailsResponse {
    fn from(v: SeriesDetailsView) -> Self {
        Self {
            series_type: v.series_type,
            broadcast_type: v.broadcast_type,
            network_name: v.network_name,
            air_time: v.air_time,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tvdb_id: Option<i64>,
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
            tvdb_id: v.tvdb_id,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poster_rev: Option<String>,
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
            poster_rev: v.poster_rev,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_title: Option<String>,
    pub sort_title: String,
    pub year: Option<i32>,
    pub status: String,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poster_rev: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backdrop_rev: Option<String>,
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
            original_title: v.original_title,
            sort_title: v.sort_title,
            year: v.year,
            status: v.status,
            poster_url: v.poster_url,
            backdrop_url: v.backdrop_url,
            poster_rev: v.poster_rev,
            backdrop_rev: v.backdrop_rev,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_title: Option<String>,
    pub sort_title: String,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub status: String,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub banner_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clearlogo_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poster_rev: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backdrop_rev: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub banner_rev: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clearlogo_rev: Option<String>,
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
            original_title: v.original_title,
            sort_title: v.sort_title,
            year: v.year,
            overview: v.overview,
            status: v.status,
            poster_url: v.poster_url,
            backdrop_url: v.backdrop_url,
            banner_url: v.banner_url,
            clearlogo_url: v.clearlogo_url,
            poster_rev: v.poster_rev,
            backdrop_rev: v.backdrop_rev,
            banner_rev: v.banner_rev,
            clearlogo_rev: v.clearlogo_rev,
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
    #[serde(default)]
    pub episode_ordering: Option<EpisodeOrdering>,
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
    #[serde(default)]
    pub tvdb_id: Option<i64>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tvdb_id: Option<i64>,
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
            tvdb_id: v.tvdb_id,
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
    pub monitor_new_items: Option<MonitorNewItems>,
    #[serde(default)]
    pub series_type: Option<SeriesType>,
    #[serde(default)]
    pub episode_ordering: Option<EpisodeOrdering>,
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
