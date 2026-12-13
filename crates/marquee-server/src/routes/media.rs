use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{
    AnimeMappingQuery, AnimeMappingView, BulkUpdateTargetsInput, CollectionDetail,
    CollectionPartView, CollectionSummary, CreateVersionTargetInput, EnqueueJobRequest,
    EpisodeSyncSummary, EpisodeView, ExternalIdView, GenreView, JOB_COLLECTION_SYNC,
    JOB_LIBRARY_RESCAN, JOB_TARGET_MOVE, JOB_TARGET_SEARCH, LookupResultView, MediaAliasView,
    MediaCatalogFilter, MediaFileView, MediaItemDetail, MediaItemSummary, MoveTargetRequest,
    MovieDetailsView, SeasonWithEpisodesView, SeriesDetailsView, TargetEpisodeView,
    TargetListFilter, UnmatchedCountView, UnmatchedFileView, UnmatchedItemView,
    UnmatchedSummaryView,
    UpdateCollectionInput, UpdateMediaItemInput, UpdateVersionTargetInput, UpsertAliasInput,
    UpsertCollectionInput, UpsertCollectionPartInput, UpsertEpisodeInput, UpsertMovieInput,
    UpsertSeasonInput, UpsertSeriesInput, VersionTargetDetail, VersionTargetSummary,
};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::{
    AnimeMappingId, CollectionId, EpisodeId, EpisodeOrdering, ExternalIdProvider, GenreId,
    LibraryId, MediaFileId, MediaItemId, MediaType, MinimumAvailability, MonitorPreset,
    QualityProfileId, QueueClass, RootFolderId, RoutingMode, RoutingRuleId, SeasonId, SeriesType,
    SourceKind, TagId, VersionTargetId,
};

use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AuthUser, ServerState};
use crate::proxy::RequestContext;
use crate::routes::jobs::AsyncJobAcceptedResponse;
use crate::routes::routing::{MoveCollisionActionBody, RoutingSuggestionResponse};

fn deserialize_double_option<'de, T, D>(de: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(de).map(Some)
}

fn default_true() -> bool {
    true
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
    pub original_language: Option<String>,
    pub collection_id: Option<CollectionId>,
    pub collection_name: Option<String>,
    pub last_metadata_sync_at: Option<DateTime<Utc>>,
    pub movie_details: Option<MovieDetailsResponse>,
    pub series_details: Option<SeriesDetailsResponse>,
    pub external_ids: Vec<ExternalIdDto>,
    pub aliases: Vec<MediaAliasDto>,
    pub genres: Vec<GenreResponse>,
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
            original_language: v.original_language,
            collection_id: v.collection_id,
            collection_name: v.collection_name,
            last_metadata_sync_at: v.last_metadata_sync_at,
            movie_details: v.movie_details.map(Into::into),
            series_details: v.series_details.map(Into::into),
            external_ids: v.external_ids.into_iter().map(Into::into).collect(),
            aliases: v.aliases.into_iter().map(Into::into).collect(),
            genres: v.genres.into_iter().map(Into::into).collect(),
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

fn default_series_type() -> SeriesType {
    SeriesType::Standard
}

fn default_episode_ordering() -> EpisodeOrdering {
    EpisodeOrdering::TmdbAired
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

#[derive(Debug, Serialize, ToSchema)]
pub struct VersionTargetSummaryResponse {
    pub id: VersionTargetId,
    pub media_item_id: MediaItemId,
    pub library_id: LibraryId,
    pub root_folder_id: RootFolderId,
    pub label: String,
    pub folder_path: String,
    pub quality_profile_id: Option<QualityProfileId>,
    pub monitored: bool,
    pub monitor_preset: MonitorPreset,
    pub edition: Option<String>,
    pub minimum_availability: MinimumAvailability,
    pub use_season_folders: bool,
    pub source_kind: SourceKind,
    pub file_count: i32,
    pub total_size_bytes: i64,
    pub monitored_episode_count: i32,
    pub available_episode_count: i32,
    pub missing_monitored_count: i32,
    pub best_resolution: Option<String>,
    pub best_hdr: Option<String>,
    pub cutoff_met: bool,
    pub routing_mode: RoutingMode,
    pub routed_by_rule_id: Option<RoutingRuleId>,
    pub tag_ids: Vec<TagId>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<VersionTargetSummary> for VersionTargetSummaryResponse {
    fn from(v: VersionTargetSummary) -> Self {
        Self {
            id: v.id,
            media_item_id: v.media_item_id,
            library_id: v.library_id,
            root_folder_id: v.root_folder_id,
            label: v.label,
            folder_path: v.folder_path,
            quality_profile_id: v.quality_profile_id,
            monitored: v.monitored,
            monitor_preset: v.monitor_preset,
            edition: v.edition,
            minimum_availability: v.minimum_availability,
            use_season_folders: v.use_season_folders,
            source_kind: v.source_kind,
            file_count: v.file_count,
            total_size_bytes: v.total_size_bytes,
            monitored_episode_count: v.monitored_episode_count,
            available_episode_count: v.available_episode_count,
            missing_monitored_count: v.missing_monitored_count,
            best_resolution: v.best_resolution,
            best_hdr: v.best_hdr,
            cutoff_met: v.cutoff_met,
            routing_mode: v.routing_mode,
            routed_by_rule_id: v.routed_by_rule_id,
            tag_ids: v.tag_ids,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TargetEpisodeResponse {
    pub episode_id: EpisodeId,
    pub season_number: i32,
    pub episode_number: i32,
    pub monitored: bool,
    pub has_file: bool,
    pub cutoff_met: bool,
}

impl From<TargetEpisodeView> for TargetEpisodeResponse {
    fn from(v: TargetEpisodeView) -> Self {
        Self {
            episode_id: v.episode_id,
            season_number: v.season_number,
            episode_number: v.episode_number,
            monitored: v.monitored,
            has_file: v.has_file,
            cutoff_met: v.cutoff_met,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MediaFileResponse {
    pub id: MediaFileId,
    pub version_target_id: VersionTargetId,
    pub relative_path: String,
    pub size_bytes: i64,
    pub part_number: Option<i32>,
    pub resolution: Option<String>,
    pub video_codec: Option<String>,
    pub hdr_format: Option<String>,
    pub audio_codec: Option<String>,
    pub audio_channels: Option<String>,
    pub audio_languages: Option<String>,
    pub subtitle_languages: Option<String>,
    pub release_group: Option<String>,
    pub quality_source: Option<String>,
    pub quality_tier: Option<String>,
    pub custom_format_score: Option<i32>,
    pub edition: Option<String>,
    pub original_filename: Option<String>,
    pub media_info_json: Option<String>,
    pub episode_ids: Vec<EpisodeId>,
    pub discovered_at: DateTime<Utc>,
}

impl From<MediaFileView> for MediaFileResponse {
    fn from(v: MediaFileView) -> Self {
        Self {
            id: v.id,
            version_target_id: v.version_target_id,
            relative_path: v.relative_path,
            size_bytes: v.size_bytes,
            part_number: v.part_number,
            resolution: v.resolution,
            video_codec: v.video_codec,
            hdr_format: v.hdr_format,
            audio_codec: v.audio_codec,
            audio_channels: v.audio_channels,
            audio_languages: v.audio_languages,
            subtitle_languages: v.subtitle_languages,
            release_group: v.release_group,
            quality_source: v.quality_source,
            quality_tier: v.quality_tier,
            custom_format_score: v.custom_format_score,
            edition: v.edition,
            original_filename: v.original_filename,
            media_info_json: v.media_info_json,
            episode_ids: v.episode_ids,
            discovered_at: v.discovered_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct VersionTargetDetailResponse {
    pub summary: VersionTargetSummaryResponse,
    pub files: Vec<MediaFileResponse>,
    pub episodes: Vec<TargetEpisodeResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub routing_suggestion: Option<RoutingSuggestionResponse>,
}

impl From<VersionTargetDetail> for VersionTargetDetailResponse {
    fn from(v: VersionTargetDetail) -> Self {
        Self {
            summary: v.summary.into(),
            files: v.files.into_iter().map(Into::into).collect(),
            episodes: v.episodes.into_iter().map(Into::into).collect(),
            routing_suggestion: v.routing_suggestion.map(Into::into),
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateTargetBody {
    pub library_id: LibraryId,
    pub root_folder_id: RootFolderId,
    #[serde(default = "default_target_label")]
    pub label: String,
    pub folder_path: String,
    pub quality_profile_id: Option<QualityProfileId>,
    #[serde(default = "default_true")]
    pub monitored: bool,
    #[serde(default = "default_monitor_preset")]
    pub monitor_preset: MonitorPreset,
    pub edition: Option<String>,
    #[serde(default = "default_min_avail")]
    pub minimum_availability: MinimumAvailability,
    #[serde(default = "default_true")]
    pub use_season_folders: bool,
    #[serde(default = "default_source_kind")]
    pub source_kind: SourceKind,
    #[serde(default)]
    pub tag_ids: Vec<TagId>,
    #[serde(default)]
    pub inherit_library_defaults: bool,
    /// When true and the created target is monitored, enqueues a background `target_search` job.
    #[serde(default)]
    pub search_on_add: bool,
    #[serde(default)]
    pub routing_mode: Option<RoutingMode>,
    #[serde(default)]
    pub routed_by_rule_id: Option<RoutingRuleId>,
}

fn default_target_label() -> String {
    "Default".to_string()
}
fn default_monitor_preset() -> MonitorPreset {
    MonitorPreset::All
}
fn default_min_avail() -> MinimumAvailability {
    MinimumAvailability::Released
}
fn default_source_kind() -> SourceKind {
    SourceKind::Manual
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateTargetBody {
    pub label: Option<String>,
    pub folder_path: Option<String>,
    pub root_folder_id: Option<RootFolderId>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<QualityProfileId>)]
    pub quality_profile_id: Option<Option<QualityProfileId>>,
    pub monitored: Option<bool>,
    pub monitor_preset: Option<MonitorPreset>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub edition: Option<Option<String>>,
    pub minimum_availability: Option<MinimumAvailability>,
    pub use_season_folders: Option<bool>,
    pub tag_ids: Option<Vec<TagId>>,
    pub routing_mode: Option<RoutingMode>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<RoutingRuleId>)]
    pub routed_by_rule_id: Option<Option<RoutingRuleId>>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct MoveTargetBody {
    pub dest_library_id: LibraryId,
    pub dest_root_folder_id: RootFolderId,
    pub dest_folder_path: Option<String>,
    pub new_label: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub new_edition: Option<Option<String>>,
    pub new_tag_ids: Option<Vec<TagId>>,
    #[serde(default = "default_true")]
    pub move_files: bool,
    #[serde(default)]
    pub collision_action: MoveCollisionActionBody,
    pub routing_mode: Option<RoutingMode>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<RoutingRuleId>)]
    pub routed_by_rule_id: Option<Option<RoutingRuleId>>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ApplyMonitorPresetBody {
    pub preset: MonitorPreset,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SetSeasonMonitoringBody {
    pub monitored: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SetEpisodesMonitoringBody {
    pub version_target_id: VersionTargetId,
    pub episode_ids: Vec<EpisodeId>,
    pub monitored: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct BulkEditTargetsBody {
    pub target_ids: Vec<VersionTargetId>,
    pub monitored: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<QualityProfileId>)]
    pub quality_profile_id: Option<Option<QualityProfileId>>,
    pub root_folder_id: Option<RootFolderId>,
    pub minimum_availability: Option<MinimumAvailability>,
    #[serde(default)]
    pub add_tag_ids: Vec<TagId>,
    #[serde(default)]
    pub remove_tag_ids: Vec<TagId>,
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

#[derive(Debug, Deserialize, IntoParams)]
pub struct ListTargetsQuery {
    pub library_id: Option<i64>,
    pub media_item_id: Option<i64>,
    pub monitored: Option<bool>,
    #[serde(default)]
    pub wanted_missing: bool,
    #[serde(default)]
    pub wanted_cutoff: bool,
    pub tag_id: Option<i64>,
    pub quality_profile_id: Option<i64>,
    pub page: Option<u64>,
    pub page_size: Option<u64>,
}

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

#[derive(Debug, Serialize, ToSchema)]
pub struct CollectionPartResponse {
    pub tmdb_movie_id: i32,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub release_date: Option<String>,
    pub media_item_id: Option<MediaItemId>,
    pub has_file: bool,
    pub excluded: bool,
}

impl From<CollectionPartView> for CollectionPartResponse {
    fn from(v: CollectionPartView) -> Self {
        Self {
            tmdb_movie_id: v.tmdb_movie_id,
            title: v.title,
            year: v.year,
            poster_url: v.poster_url,
            release_date: v.release_date,
            media_item_id: v.media_item_id,
            has_file: v.has_file,
            excluded: v.excluded,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CollectionSummaryResponse {
    pub id: CollectionId,
    pub tmdb_id: i32,
    pub title: String,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub monitored: bool,
    pub library_id: Option<LibraryId>,
    pub root_folder_id: Option<RootFolderId>,
    pub quality_profile_id: Option<QualityProfileId>,
    pub minimum_availability: MinimumAvailability,
    pub search_on_add: bool,
    pub part_count: usize,
    pub available_count: usize,
    pub owned_count: usize,
    pub missing_count: usize,
    pub parts: Vec<CollectionPartResponse>,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<CollectionSummary> for CollectionSummaryResponse {
    fn from(v: CollectionSummary) -> Self {
        Self {
            id: v.id,
            tmdb_id: v.tmdb_id,
            title: v.title,
            overview: v.overview,
            poster_url: v.poster_url,
            backdrop_url: v.backdrop_url,
            monitored: v.monitored,
            library_id: v.library_id,
            root_folder_id: v.root_folder_id,
            quality_profile_id: v.quality_profile_id,
            minimum_availability: v.minimum_availability,
            search_on_add: v.search_on_add,
            part_count: v.part_count,
            available_count: v.available_count,
            owned_count: v.owned_count,
            missing_count: v.missing_count,
            parts: v.parts.into_iter().map(Into::into).collect(),
            last_synced_at: v.last_synced_at,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CollectionDetailResponse {
    pub summary: CollectionSummaryResponse,
    pub parts: Vec<CollectionPartResponse>,
}

impl From<CollectionDetail> for CollectionDetailResponse {
    fn from(v: CollectionDetail) -> Self {
        Self {
            summary: v.summary.into(),
            parts: v.parts.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpsertCollectionPartBody {
    pub tmdb_movie_id: i32,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub release_date: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpsertCollectionBody {
    pub tmdb_id: i32,
    pub title: String,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    #[serde(default)]
    pub parts: Vec<UpsertCollectionPartBody>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateCollectionBody {
    pub monitored: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<LibraryId>)]
    pub library_id: Option<Option<LibraryId>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<RootFolderId>)]
    pub root_folder_id: Option<Option<RootFolderId>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<QualityProfileId>)]
    pub quality_profile_id: Option<Option<QualityProfileId>>,
    pub minimum_availability: Option<MinimumAvailability>,
    pub search_on_add: Option<bool>,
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
        (status = 200, description = "Local catalog + TMDB lookup results", body = [MediaLookupResult])
    )
)]
async fn lookup_media(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<MediaLookupParams>,
) -> Result<Json<Vec<MediaLookupResult>>, ApiError> {
    principal.require_permission("library.view")?;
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
        (status = 200, description = "Lookup Fribb anime ID cross-mappings", body = [AnimeMappingResponse])
    )
)]
async fn lookup_anime_mappings(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<AnimeMappingQueryParams>,
) -> Result<Json<Vec<AnimeMappingResponse>>, ApiError> {
    principal.require_permission("library.view")?;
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
    path = "/media/{id}/targets",
    tag = "Targets",
    params(("id" = MediaItemId, Path, description = "Media item ID")),
    request_body = CreateTargetBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Version target created", body = VersionTargetDetailResponse)
    )
)]
async fn create_target(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<CreateTargetBody>,
) -> Result<(StatusCode, Json<VersionTargetDetailResponse>), ApiError> {
    principal.require_permission("library.manage")?;
    let target = state
        .runtime
        .targets
        .create_target_with_routing(
            CreateVersionTargetInput {
                media_item_id: MediaItemId::new(id),
                library_id: body.library_id,
                root_folder_id: body.root_folder_id,
                label: body.label,
                folder_path: body.folder_path,
                quality_profile_id: body.quality_profile_id,
                monitored: body.monitored,
                monitor_preset: body.monitor_preset,
                edition: body.edition,
                minimum_availability: body.minimum_availability,
                use_season_folders: body.use_season_folders,
                source_kind: body.source_kind,
                tag_ids: body.tag_ids,
                inherit_library_defaults: body.inherit_library_defaults,
            },
            body.routing_mode.unwrap_or(RoutingMode::Auto),
            body.routed_by_rule_id,
        )
        .await?;

    if body.search_on_add && target.summary.monitored && principal.has_permission("queue.manage") {
        let target_id = target.summary.id;
        if let Err(err) = state
            .runtime
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: JOB_TARGET_SEARCH.to_string(),
                queue_class: QueueClass::ExternalApi,
                dedup_key: Some(format!("target_search:{target_id}")),
                priority: 10,
                payload: json!({ "version_target_id": target_id.as_i64() }),
                max_attempts: 1,
                created_by_user_id: Some(principal.user_id),
            })
            .await
        {
            tracing::warn!(
                version_target_id = %target_id,
                error = %err,
                "failed enqueuing search_on_add target_search job"
            );
        }
    }

    Ok((StatusCode::CREATED, Json(target.into())))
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

#[utoipa::path(
    get,
    path = "/targets",
    tag = "Targets",
    params(ListTargetsQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated version targets", body = Paginated<VersionTargetSummaryResponse>)
    )
)]
async fn list_targets(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<ListTargetsQuery>,
) -> Result<Json<Paginated<VersionTargetSummaryResponse>>, ApiError> {
    principal.require_permission("library.view")?;
    let page = PageRequest {
        page: q.page,
        page_size: q.page_size,
    };
    let res = state
        .runtime
        .targets
        .list_targets(
            TargetListFilter {
                library_id: q.library_id.map(LibraryId::new),
                media_item_id: q.media_item_id.map(MediaItemId::new),
                monitored: q.monitored,
                wanted_missing: q.wanted_missing,
                wanted_cutoff: q.wanted_cutoff,
                tag_id: q.tag_id.map(TagId::new),
                quality_profile_id: q.quality_profile_id.map(QualityProfileId::new),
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
    path = "/targets/{id}",
    tag = "Targets",
    params(("id" = VersionTargetId, Path, description = "Version target ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Version target detail", body = VersionTargetDetailResponse),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn get_target(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<VersionTargetDetailResponse>, ApiError> {
    principal.require_permission("library.view")?;
    let target = state
        .runtime
        .targets
        .get_target(VersionTargetId::new(id))
        .await?;
    Ok(Json(target.into()))
}

#[utoipa::path(
    patch,
    path = "/targets/{id}",
    tag = "Targets",
    params(("id" = VersionTargetId, Path, description = "Version target ID")),
    request_body = UpdateTargetBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Version target updated", body = VersionTargetDetailResponse),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn update_target(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<UpdateTargetBody>,
) -> Result<Json<VersionTargetDetailResponse>, ApiError> {
    principal.require_permission("library.manage")?;
    let updated = state
        .runtime
        .targets
        .update_target(
            VersionTargetId::new(id),
            UpdateVersionTargetInput {
                label: body.label,
                folder_path: body.folder_path,
                root_folder_id: body.root_folder_id,
                quality_profile_id: body.quality_profile_id,
                monitored: body.monitored,
                monitor_preset: body.monitor_preset,
                edition: body.edition,
                minimum_availability: body.minimum_availability,
                use_season_folders: body.use_season_folders,
                tag_ids: body.tag_ids,
                routing_mode: body.routing_mode,
                routed_by_rule_id: body.routed_by_rule_id,
            },
        )
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    post,
    path = "/targets/{id}/move",
    tag = "Targets",
    params(("id" = VersionTargetId, Path, description = "Version target ID")),
    request_body = MoveTargetBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 202, description = "Target move job queued", body = AsyncJobAcceptedResponse),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn move_target(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<MoveTargetBody>,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("library.manage")?;
    if matches!(
        body.collision_action,
        MoveCollisionActionBody::ReplaceExisting { .. }
    ) {
        principal.require_permission("library.delete")?;
    }

    let target_id = VersionTargetId::new(id);
    // Ensure the target exists before enqueueing background work.
    let target = state.runtime.targets.get_target(target_id).await?;

    let cfg = state
        .runtime
        .importer
        .get_media_management_config()
        .await?;
    if cfg.read_only_mode {
        if body.move_files && !target.files.is_empty() {
            return Err(marquee_core::CoreError::Forbidden(
                "Cannot move files on disk while read_only_mode is enabled".to_string(),
            )
            .into());
        }
        if let MoveCollisionActionBody::ReplaceExisting { replace_target_id } =
            &body.collision_action
        {
            let rep = state.runtime.targets.get_target(*replace_target_id).await?;
            if !rep.files.is_empty() {
                return Err(marquee_core::CoreError::Forbidden(
                    "Cannot replace existing target files while read_only_mode is enabled"
                        .to_string(),
                )
                .into());
            }
        }
    }

    let move_req = MoveTargetRequest {
        version_target_id: target_id,
        dest_library_id: body.dest_library_id,
        dest_root_folder_id: body.dest_root_folder_id,
        dest_folder_path: body.dest_folder_path,
        new_label: body.new_label,
        new_edition: body.new_edition,
        new_tag_ids: body.new_tag_ids,
        move_files: body.move_files,
        collision_action: body.collision_action.into(),
        routing_mode: body.routing_mode,
        routed_by_rule_id: body.routed_by_rule_id,
    };

    let payload = serde_json::to_value(&move_req)
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("serialize target_move payload: {e}")))?;

    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_TARGET_MOVE.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some(format!("target_move:{id}")),
            priority: 10,
            payload,
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;

    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct DeleteTargetQuery {
    #[serde(default)]
    pub delete_files: bool,
    #[serde(default)]
    pub add_import_exclusion: bool,
}

#[utoipa::path(
    delete,
    path = "/targets/{id}",
    tag = "Targets",
    params(
        ("id" = VersionTargetId, Path, description = "Version target ID"),
        DeleteTargetQuery
    ),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Version target deleted"),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn delete_target(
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
        .delete_target(
            VersionTargetId::new(id),
            q.delete_files,
            q.add_import_exclusion,
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media.target_deleted",
            None,
            &ctx,
            json!({
                "target_id": id,
                "delete_files": q.delete_files,
                "add_import_exclusion": q.add_import_exclusion,
            }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    patch,
    path = "/targets/{id}/monitoring",
    tag = "Targets",
    params(("id" = VersionTargetId, Path, description = "Version target ID")),
    request_body = ApplyMonitorPresetBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Monitor preset applied", body = VersionTargetDetailResponse)
    )
)]
async fn apply_target_monitor_preset(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<ApplyMonitorPresetBody>,
) -> Result<Json<VersionTargetDetailResponse>, ApiError> {
    principal.require_permission("library.manage")?;
    let updated = state
        .runtime
        .targets
        .apply_monitor_preset(VersionTargetId::new(id), body.preset)
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    patch,
    path = "/targets/{id}/seasons/{season_number}/monitoring",
    tag = "Targets",
    params(
        ("id" = VersionTargetId, Path, description = "Version target ID"),
        ("season_number" = i32, Path, description = "Season number")
    ),
    request_body = SetSeasonMonitoringBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Season episodes monitoring updated", body = VersionTargetDetailResponse)
    )
)]
async fn set_season_monitoring(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path((id, season_number)): Path<(i64, i32)>,
    Json(body): Json<SetSeasonMonitoringBody>,
) -> Result<Json<VersionTargetDetailResponse>, ApiError> {
    principal.require_permission("library.manage")?;
    let updated = state
        .runtime
        .targets
        .set_season_monitoring(VersionTargetId::new(id), season_number, body.monitored)
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    patch,
    path = "/episodes/monitoring",
    tag = "Targets",
    request_body = SetEpisodesMonitoringBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Episode monitoring updated", body = VersionTargetDetailResponse)
    )
)]
async fn set_episodes_monitoring(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(body): Json<SetEpisodesMonitoringBody>,
) -> Result<Json<VersionTargetDetailResponse>, ApiError> {
    principal.require_permission("library.manage")?;
    let updated = state
        .runtime
        .targets
        .set_episode_monitoring(body.version_target_id, &body.episode_ids, body.monitored)
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    post,
    path = "/targets/bulk-edit",
    tag = "Targets",
    request_body = BulkEditTargetsBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Targets updated in bulk", body = [VersionTargetSummaryResponse])
    )
)]
async fn bulk_edit_targets(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(body): Json<BulkEditTargetsBody>,
) -> Result<Json<Vec<VersionTargetSummaryResponse>>, ApiError> {
    principal.require_permission("library.manage")?;
    let updated = state
        .runtime
        .targets
        .bulk_update_targets(BulkUpdateTargetsInput {
            target_ids: body.target_ids,
            monitored: body.monitored,
            quality_profile_id: body.quality_profile_id,
            root_folder_id: body.root_folder_id,
            minimum_availability: body.minimum_availability,
            add_tag_ids: body.add_tag_ids,
            remove_tag_ids: body.remove_tag_ids,
        })
        .await?;
    Ok(Json(updated.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    delete,
    path = "/files/{id}",
    tag = "Files",
    params(("id" = MediaFileId, Path, description = "Media file ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Media file unlinked and rollups updated", body = MediaFileResponse),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn delete_media_file(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<MediaFileResponse>, ApiError> {
    principal.require_permission("library.delete")?;
    let removed = state
        .runtime
        .targets
        .remove_media_file(MediaFileId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media.file_deleted",
            None,
            &ctx,
            json!({
                "media_file_id": id,
                "relative_path": removed.relative_path,
            }),
        )
        .await;
    Ok(Json(removed.into()))
}

#[utoipa::path(
    get,
    path = "/collections",
    tag = "Collections",
    params(PageRequest),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated movie collections", body = Paginated<CollectionSummaryResponse>)
    )
)]
async fn list_collections(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(page): Query<PageRequest>,
) -> Result<Json<Paginated<CollectionSummaryResponse>>, ApiError> {
    principal.require_permission("library.view")?;
    let cols = state.runtime.catalog.list_collections(page).await?;
    Ok(Json(Paginated {
        items: cols.items.into_iter().map(Into::into).collect(),
        page: cols.page,
        page_size: cols.page_size,
        total: cols.total,
        has_more: cols.has_more,
        next_cursor: cols.next_cursor,
    }))
}

#[utoipa::path(
    post,
    path = "/collections",
    tag = "Collections",
    request_body = UpsertCollectionBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Collection upserted", body = CollectionDetailResponse)
    )
)]
async fn upsert_collection(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(body): Json<UpsertCollectionBody>,
) -> Result<(StatusCode, Json<CollectionDetailResponse>), ApiError> {
    principal.require_permission("library.manage")?;
    if body.parts.len() > 500 {
        return Err(ApiError::BadRequest(
            "collection parts cannot exceed 500 entries".to_string(),
        ));
    }
    let col = state
        .runtime
        .catalog
        .upsert_collection(UpsertCollectionInput {
            tmdb_id: body.tmdb_id,
            title: body.title,
            overview: body.overview,
            poster_url: body.poster_url,
            backdrop_url: body.backdrop_url,
            parts: body
                .parts
                .into_iter()
                .map(|p| UpsertCollectionPartInput {
                    tmdb_movie_id: p.tmdb_movie_id,
                    title: p.title,
                    year: p.year,
                    poster_url: p.poster_url,
                    release_date: p.release_date,
                })
                .collect(),
        })
        .await?;
    Ok((StatusCode::CREATED, Json(col.into())))
}

#[utoipa::path(
    get,
    path = "/collections/{id}",
    tag = "Collections",
    params(("id" = CollectionId, Path, description = "Collection ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Collection detail", body = CollectionDetailResponse),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn get_collection(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<CollectionDetailResponse>, ApiError> {
    principal.require_permission("library.view")?;
    let col = state
        .runtime
        .catalog
        .get_collection(CollectionId::new(id))
        .await?;
    Ok(Json(col.into()))
}

#[utoipa::path(
    patch,
    path = "/collections/{id}",
    tag = "Collections",
    params(("id" = CollectionId, Path, description = "Collection ID")),
    request_body = UpdateCollectionBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Collection updated", body = CollectionDetailResponse),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn update_collection(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<UpdateCollectionBody>,
) -> Result<Json<CollectionDetailResponse>, ApiError> {
    principal.require_permission("library.manage")?;
    let col = state
        .runtime
        .catalog
        .update_collection(
            CollectionId::new(id),
            UpdateCollectionInput {
                monitored: body.monitored,
                library_id: body.library_id,
                root_folder_id: body.root_folder_id,
                quality_profile_id: body.quality_profile_id,
                minimum_availability: body.minimum_availability,
                search_on_add: body.search_on_add,
            },
        )
        .await?;
    Ok(Json(col.into()))
}

#[utoipa::path(
    post,
    path = "/collections/sync",
    tag = "Collections",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 202, description = "Collection discovery and sync job queued", body = AsyncJobAcceptedResponse),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn sync_collections(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("library.manage")?;
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_COLLECTION_SYNC.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some(JOB_COLLECTION_SYNC.to_string()),
            priority: 5,
            payload: json!({}),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

#[utoipa::path(
    post,
    path = "/collections/{id}/sync",
    tag = "Collections",
    params(("id" = CollectionId, Path, description = "Collection ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Collection refreshed from TMDB", body = CollectionDetailResponse),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn sync_collection(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<CollectionDetailResponse>, ApiError> {
    principal.require_permission("library.manage")?;
    let tmdb = state.runtime.settings.tmdb_client().await?;
    let col = state
        .runtime
        .catalog
        .sync_collection_by_id(&tmdb, CollectionId::new(id))
        .await?;
    Ok(Json(col.into()))
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct UnmatchedQuery {
    pub library_id: Option<i64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UnmatchedItemResponse {
    pub id: MediaItemId,
    pub title: String,
    pub year: Option<i32>,
    pub media_type: MediaType,
    pub library_id: Option<LibraryId>,
    pub library_name: Option<String>,
    pub folder_path: Option<String>,
    pub sample_file: Option<String>,
    pub file_count: i64,
    pub total_size_bytes: i64,
}

impl From<UnmatchedItemView> for UnmatchedItemResponse {
    fn from(v: UnmatchedItemView) -> Self {
        Self {
            id: v.id,
            title: v.title,
            year: v.year,
            media_type: v.media_type,
            library_id: v.library_id,
            library_name: v.library_name,
            folder_path: v.folder_path,
            sample_file: v.sample_file,
            file_count: v.file_count,
            total_size_bytes: v.total_size_bytes,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UnmatchedFileResponse {
    pub file_id: MediaFileId,
    pub media_item_id: MediaItemId,
    pub media_title: String,
    pub media_year: Option<i32>,
    pub media_type: MediaType,
    pub tmdb_id: Option<i32>,
    pub library_id: LibraryId,
    pub library_name: String,
    pub version_target_id: VersionTargetId,
    pub version_label: String,
    pub relative_path: String,
    pub size_bytes: i64,
    pub resolution: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
}

impl From<UnmatchedFileView> for UnmatchedFileResponse {
    fn from(v: UnmatchedFileView) -> Self {
        Self {
            file_id: v.file_id,
            media_item_id: v.media_item_id,
            media_title: v.media_title,
            media_year: v.media_year,
            media_type: v.media_type,
            tmdb_id: v.tmdb_id,
            library_id: v.library_id,
            library_name: v.library_name,
            version_target_id: v.version_target_id,
            version_label: v.version_label,
            relative_path: v.relative_path,
            size_bytes: v.size_bytes,
            resolution: v.resolution,
            video_codec: v.video_codec,
            audio_codec: v.audio_codec,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UnmatchedSummaryResponse {
    pub unmatched_items: Vec<UnmatchedItemResponse>,
    pub unmatched_files: Vec<UnmatchedFileResponse>,
    pub total_count: usize,
}

impl From<UnmatchedSummaryView> for UnmatchedSummaryResponse {
    fn from(v: UnmatchedSummaryView) -> Self {
        Self {
            unmatched_items: v.unmatched_items.into_iter().map(Into::into).collect(),
            unmatched_files: v.unmatched_files.into_iter().map(Into::into).collect(),
            total_count: v.total_count,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct RematchMediaBody {
    pub tmdb_id: i32,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AssignFileEpisodesBody {
    pub episode_ids: Vec<EpisodeId>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UnmatchedCountResponse {
    pub unmatched_items_count: usize,
    pub unmatched_files_count: usize,
    pub total_count: usize,
}

impl From<UnmatchedCountView> for UnmatchedCountResponse {
    fn from(v: UnmatchedCountView) -> Self {
        Self {
            unmatched_items_count: v.unmatched_items_count,
            unmatched_files_count: v.unmatched_files_count,
            total_count: v.total_count,
        }
    }
}

#[utoipa::path(
    get,
    path = "/library/unmatched",
    tag = "Media",
    params(UnmatchedQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Unmatched titles and unlinked episode files", body = UnmatchedSummaryResponse))
)]
async fn list_unmatched(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<UnmatchedQuery>,
) -> Result<Json<UnmatchedSummaryResponse>, ApiError> {
    principal.require_permission("library.view")?;
    let res = state
        .runtime
        .catalog
        .list_unmatched(q.library_id.map(LibraryId::new))
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    get,
    path = "/library/unmatched/count",
    tag = "Media",
    params(UnmatchedQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Lightweight count of unmatched titles and unlinked episode files", body = UnmatchedCountResponse))
)]
async fn count_unmatched(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<UnmatchedQuery>,
) -> Result<Json<UnmatchedCountResponse>, ApiError> {
    principal.require_permission("library.view")?;
    let res = state
        .runtime
        .catalog
        .count_unmatched(q.library_id.map(LibraryId::new))
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    post,
    path = "/media/{id}/refresh-metadata",
    tag = "Media",
    params(("id" = MediaItemId, Path, description = "Media item ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Metadata refreshed from TMDB", body = MediaItemDetailResponse))
)]
async fn refresh_media_metadata(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<MediaItemDetailResponse>, ApiError> {
    principal.require_permission("library.manage")?;
    let tmdb = state.runtime.settings.tmdb_client().await?;
    let updated = state
        .runtime
        .catalog
        .refresh_metadata_with_tmdb_and_quality(
            MediaItemId::new(id),
            &tmdb,
            None,
            Some(&state.runtime.quality),
        )
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    post,
    path = "/media/{id}/rematch",
    tag = "Media",
    params(("id" = MediaItemId, Path, description = "Media item ID")),
    request_body = RematchMediaBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Media item re-matched to TMDB ID and refreshed", body = MediaItemDetailResponse))
)]
async fn rematch_media_item(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<RematchMediaBody>,
) -> Result<Json<MediaItemDetailResponse>, ApiError> {
    principal.require_permission("library.manage")?;
    let tmdb = state.runtime.settings.tmdb_client().await?;
    let mid = MediaItemId::new(id);
    let updated = state
        .runtime
        .catalog
        .refresh_metadata_with_tmdb_and_quality(
            mid,
            &tmdb,
            Some(body.tmdb_id),
            Some(&state.runtime.quality),
        )
        .await?;
    if updated.media_type != MediaType::Movie {
        let _ = state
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
            .await;
    }
    Ok(Json(updated.into()))
}

#[utoipa::path(
    post,
    path = "/files/{id}/assign-episodes",
    tag = "Media",
    params(("id" = MediaFileId, Path, description = "Media file ID")),
    request_body = AssignFileEpisodesBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 204, description = "Media file assigned to episodes"))
)]
async fn assign_file_episodes(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
    Json(body): Json<AssignFileEpisodesBody>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("library.manage")?;
    state
        .runtime
        .catalog
        .assign_file_episodes(MediaFileId::new(id), body.episode_ids)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_media))
        .routes(routes!(list_unmatched))
        .routes(routes!(count_unmatched))
        .routes(routes!(upsert_movie))
        .routes(routes!(upsert_series))
        .routes(routes!(list_genres))
        .routes(routes!(lookup_media))
        .routes(routes!(lookup_anime_mappings))
        .routes(routes!(get_media_item, update_media_item, delete_media_item))
        .routes(routes!(refresh_media_metadata))
        .routes(routes!(rematch_media_item))
        .routes(routes!(sync_media_episodes))
        .routes(routes!(create_target))
        .routes(routes!(rescan_media_item))
        .routes(routes!(list_targets))
        .routes(routes!(bulk_edit_targets))
        .routes(routes!(get_target, update_target, delete_target))
        .routes(routes!(move_target))
        .routes(routes!(apply_target_monitor_preset))
        .routes(routes!(set_season_monitoring))
        .routes(routes!(set_episodes_monitoring))
        .routes(routes!(delete_media_file))
        .routes(routes!(assign_file_episodes))
        .routes(routes!(list_collections, upsert_collection))
        .routes(routes!(sync_collections))
        .routes(routes!(get_collection, update_collection))
        .routes(routes!(sync_collection))
}
