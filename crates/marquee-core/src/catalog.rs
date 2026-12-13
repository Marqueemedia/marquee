use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use futures::future::join_all;
use marquee_domain::parser::make_sort_title;
use marquee_domain::quality::QualityProfile;
use marquee_domain::{
    AnimeMappingId, CollectionId, EpisodeId, EpisodeOrdering, ExternalIdProvider, GenreId,
    LibraryId, MediaFileId, MediaItemId, MediaType, MinimumAvailability, MonitorPreset,
    QualityProfileId, RootFolderId, SeasonId, SeriesType, VersionTargetId,
};
use marquee_integrations::metadata::{
    AnimeCourAiring, FribbEntry, ShowEpisodeKey, TmdbClient, XemEpisodeMapping,
    correlate_anime_episodes,
};
use sea_orm::sea_query::{Alias, Expr, ExprTrait, Func, LikeExpr, OnConflict, Query};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseConnection,
    DatabaseTransaction, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, Set,
};
use serde::Serialize;
use serde_json::{Value, json};

use marquee_db::entities::{
    anime_id_mappings, collection_parts, collections, episodes, genres, import_exclusions,
    libraries, media_aliases, media_external_ids, media_file_episodes, media_files,
    media_item_genres, media_items, movie_details, root_folders, seasons, series_details,
    version_target_episodes, version_targets,
};
use marquee_db::rollups::{load_domain_quality_profile_in_tx, recompute_target_rollups};
use marquee_db::{DbPools, PageRequest, Paginated};

use crate::error::{CoreError, is_foreign_key_violation, is_unique_violation};
use crate::events::{DomainEvent, EventBus};
use crate::jobs::{JobContext, JobHandler};
use crate::quality::{QualityService, load_compiled_ruleset_from_db};

pub const JOB_METADATA_REFRESH: &str = "metadata_refresh";
pub const JOB_COLLECTION_SYNC: &str = "collection_sync";

const FRIBB_INSERT_CHUNK_SIZE: usize = 1000;
const CATALOG_BATCH_CHUNK_SIZE: usize = 500;

#[derive(Debug, Clone, Serialize)]
pub struct UnmatchedItemView {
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

#[derive(Debug, Clone, Serialize)]
pub struct UnmatchedFileView {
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

#[derive(Debug, Clone, Serialize)]
pub struct UnmatchedSummaryView {
    pub unmatched_items: Vec<UnmatchedItemView>,
    pub unmatched_files: Vec<UnmatchedFileView>,
    pub total_count: usize,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct UnmatchedCountView {
    pub unmatched_items_count: usize,
    pub unmatched_files_count: usize,
    pub total_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExternalIdView {
    pub provider: ExternalIdProvider,
    pub external_id: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct MediaAliasView {
    pub alias: String,
    pub language: Option<String>,
    pub source: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct GenreView {
    pub id: GenreId,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct MovieDetailsView {
    pub in_cinemas_date: Option<String>,
    pub digital_release_date: Option<String>,
    pub physical_release_date: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SeriesDetailsView {
    pub series_type: SeriesType,
    pub broadcast_type: Option<String>,
    pub network_name: Option<String>,
    pub episode_ordering: EpisodeOrdering,
    pub tmdb_episode_group_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MediaItemSummary {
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

#[derive(Debug, Clone, Serialize)]
pub struct EpisodeView {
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

#[derive(Debug, Clone, Serialize)]
pub struct SeasonWithEpisodesView {
    pub id: SeasonId,
    pub season_number: i32,
    pub name: Option<String>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub air_date: Option<String>,
    pub episodes: Vec<EpisodeView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MediaItemDetail {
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
    pub movie_details: Option<MovieDetailsView>,
    pub series_details: Option<SeriesDetailsView>,
    pub external_ids: Vec<ExternalIdView>,
    pub aliases: Vec<MediaAliasView>,
    pub genres: Vec<GenreView>,
    pub seasons: Vec<SeasonWithEpisodesView>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct UpsertAliasInput {
    pub alias: String,
    pub language: Option<String>,
    pub source: String,
}

#[derive(Debug, Clone)]
pub struct UpsertMovieInput {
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
    pub external_ids: Vec<(ExternalIdProvider, String)>,
    pub aliases: Vec<UpsertAliasInput>,
    pub genres: Vec<String>,
    pub synced_now: bool,
}

#[derive(Debug, Clone)]
pub struct UpsertSeriesInput {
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
    pub series_type: SeriesType,
    pub broadcast_type: Option<String>,
    pub network_name: Option<String>,
    pub episode_ordering: EpisodeOrdering,
    pub tmdb_episode_group_id: Option<String>,
    pub external_ids: Vec<(ExternalIdProvider, String)>,
    pub aliases: Vec<UpsertAliasInput>,
    pub genres: Vec<String>,
    pub synced_now: bool,
}

#[derive(Debug, Clone, Default)]
pub struct UpdateMediaItemInput {
    pub media_type: Option<MediaType>,
    pub title: Option<String>,
    pub year: Option<Option<i32>>,
    pub overview: Option<Option<String>>,
    pub status: Option<Option<String>>,
    pub poster_url: Option<Option<String>>,
    pub backdrop_url: Option<Option<String>>,
    pub runtime_mins: Option<Option<i32>>,
    pub content_rating: Option<Option<String>>,
    pub original_language: Option<Option<String>>,
    pub in_cinemas_date: Option<Option<String>>,
    pub digital_release_date: Option<Option<String>>,
    pub physical_release_date: Option<Option<String>>,
    pub series_type: Option<SeriesType>,
    pub episode_ordering: Option<EpisodeOrdering>,
    pub tmdb_episode_group_id: Option<Option<String>>,
    pub network_name: Option<Option<String>>,
    pub broadcast_type: Option<Option<String>>,
    pub aliases: Option<Vec<UpsertAliasInput>>,
    pub genres: Option<Vec<String>>,
}

#[derive(Debug, Clone)]
pub struct UpsertEpisodeInput {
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

#[derive(Debug, Clone)]
pub struct UpsertSeasonInput {
    pub season_number: i32,
    pub name: Option<String>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub air_date: Option<String>,
    pub episodes: Vec<UpsertEpisodeInput>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EpisodeSyncSummary {
    pub media_item_id: MediaItemId,
    pub seasons_upserted: usize,
    pub episodes_upserted: usize,
    pub target_episodes_added: usize,
    pub targets_recomputed: usize,
}

#[derive(Debug, Clone, Default)]
pub struct MediaCatalogFilter {
    pub media_type: Option<MediaType>,
    pub search: Option<String>,
    pub year: Option<i32>,
    pub genre: Option<String>,
    pub collection_id: Option<CollectionId>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CollectionPartView {
    pub tmdb_movie_id: i32,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub release_date: Option<String>,
    pub media_item_id: Option<MediaItemId>,
    pub has_file: bool,
    pub excluded: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CollectionSummary {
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
    pub parts: Vec<CollectionPartView>,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CollectionDetail {
    pub summary: CollectionSummary,
    pub parts: Vec<CollectionPartView>,
}

#[derive(Debug, Clone)]
pub struct UpsertCollectionPartInput {
    pub tmdb_movie_id: i32,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub release_date: Option<String>,
}

#[derive(Debug, Clone)]
pub struct UpsertCollectionInput {
    pub tmdb_id: i32,
    pub title: String,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub parts: Vec<UpsertCollectionPartInput>,
}

#[derive(Debug, Clone, Default)]
pub struct UpdateCollectionInput {
    pub monitored: Option<bool>,
    pub library_id: Option<Option<LibraryId>>,
    pub root_folder_id: Option<Option<RootFolderId>>,
    pub quality_profile_id: Option<Option<QualityProfileId>>,
    pub minimum_availability: Option<MinimumAvailability>,
    pub search_on_add: Option<bool>,
}

#[derive(Debug, Clone, Default)]
pub struct AnimeMappingQuery {
    pub anilist_id: Option<i32>,
    pub anidb_id: Option<i32>,
    pub mal_id: Option<i32>,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AnimeMappingView {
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

/// Evaluate whether an episode should be monitored under `preset`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn evaluate_monitor_preset(
    preset: MonitorPreset,
    season_number: i32,
    episode_number: i32,
    air_date: Option<&str>,
    air_timestamp: Option<DateTime<Utc>>,
    has_file: bool,
    latest_season: Option<i32>,
    now: DateTime<Utc>,
) -> bool {
    match preset {
        MonitorPreset::None => false,
        MonitorPreset::All => season_number > 0,
        MonitorPreset::Future => {
            if season_number <= 0 {
                return false;
            }
            if let Some(ts) = air_timestamp {
                return ts > now;
            }
            if let Some(date_str) = air_date.map(str::trim).filter(|s| !s.is_empty()) {
                return NaiveDate::parse_from_str(date_str, "%Y-%m-%d")
                    .is_ok_and(|d| d >= now.date_naive());
            }
            true
        }
        MonitorPreset::Missing => season_number > 0 && !has_file,
        MonitorPreset::Existing => season_number > 0 && has_file,
        MonitorPreset::FirstSeason => season_number == 1,
        MonitorPreset::LatestSeason => latest_season.is_some_and(|s| s > 0 && season_number == s),
        MonitorPreset::Pilot => season_number == 1 && episode_number == 1,
    }
}

#[derive(Clone)]
pub struct CatalogService {
    db: DbPools,
    events: EventBus,
}

impl CatalogService {
    pub fn new(db: DbPools, events: EventBus) -> Self {
        Self { db, events }
    }

    pub async fn upsert_movie(&self, input: UpsertMovieInput) -> Result<MediaItemDetail, CoreError> {
        let title = validate_title(&input.title)?;
        let sort_title = compute_sort_title(&title);
        let ext_ids = normalize_external_ids(&input.external_ids)?;
        let aliases = normalize_aliases(&input.aliases);
        let genre_names = normalize_genres(&input.genres);
        let now = Utc::now().fixed_offset();

        let (item_id, was_created) = self
            .db
            .write_tx(|tx| {
                let input = input.clone();
                let title = title.clone();
                let sort_title = sort_title.clone();
                let ext_ids = ext_ids.clone();
                let aliases = aliases.clone();
                let genre_names = genre_names.clone();
                Box::pin(async move {
                    let resolved_id =
                        resolve_existing_item_id(tx, MediaType::Movie, &ext_ids).await?;
                    let status = input
                        .status
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("unknown")
                        .chars()
                        .take(32)
                        .collect::<String>();
                    let collection_id = input.collection_id.map(CollectionId::as_i64);

                    let (item_id, created) = if let Some(eid) = resolved_id {
                        let existing = media_items::Entity::find_by_id(eid)
                            .one(tx)
                            .await?
                            .ok_or_else(|| CoreError::NotFound("Media item vanished".to_string()))?;
                        let mut active: media_items::ActiveModel = existing.into();
                        active.title = Set(title);
                        active.sort_title = Set(sort_title);
                        active.year = Set(input.year);
                        active.overview = Set(input.overview);
                        active.status = Set(status);
                        active.poster_url = Set(input.poster_url);
                        active.backdrop_url = Set(input.backdrop_url);
                        active.runtime_mins = Set(input.runtime_mins);
                        active.content_rating = Set(clean_opt_len(input.content_rating, 32));
                        active.original_language = Set(clean_opt_len(input.original_language, 32));
                        if collection_id.is_some() {
                            active.collection_id = Set(collection_id);
                        }
                        if input.synced_now {
                            active.last_metadata_sync_at = Set(Some(now));
                        }
                        active.updated_at = Set(now);
                        active.update(tx).await.map_err(map_catalog_db_err)?;
                        (eid, false)
                    } else {
                        let inserted = media_items::ActiveModel {
                            media_type: Set(MediaType::Movie.as_str().to_string()),
                            title: Set(title),
                            sort_title: Set(sort_title),
                            year: Set(input.year),
                            overview: Set(input.overview),
                            status: Set(status),
                            poster_url: Set(input.poster_url),
                            backdrop_url: Set(input.backdrop_url),
                            runtime_mins: Set(input.runtime_mins),
                            content_rating: Set(clean_opt_len(input.content_rating, 32)),
                            original_language: Set(clean_opt_len(input.original_language, 32)),
                            collection_id: Set(collection_id),
                            last_metadata_sync_at: Set(input.synced_now.then_some(now)),
                            created_at: Set(now),
                            updated_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await
                        .map_err(map_catalog_db_err)?;
                        (inserted.id, true)
                    };

                    if let Some(existing_md) = movie_details::Entity::find_by_id(item_id).one(tx).await?
                    {
                        let mut active: movie_details::ActiveModel = existing_md.into();
                        active.in_cinemas_date = Set(clean_opt_len(input.in_cinemas_date, 32));
                        active.digital_release_date =
                            Set(clean_opt_len(input.digital_release_date, 32));
                        active.physical_release_date =
                            Set(clean_opt_len(input.physical_release_date, 32));
                        active.update(tx).await?;
                    } else {
                        movie_details::ActiveModel {
                            media_item_id: Set(item_id),
                            in_cinemas_date: Set(clean_opt_len(input.in_cinemas_date, 32)),
                            digital_release_date: Set(clean_opt_len(input.digital_release_date, 32)),
                            physical_release_date: Set(clean_opt_len(
                                input.physical_release_date,
                                32,
                            )),
                        }
                        .insert(tx)
                        .await?;
                    }

                    sync_external_ids(tx, item_id, &ext_ids).await?;
                    sync_aliases(tx, item_id, &aliases).await?;
                    sync_genres(tx, item_id, &genre_names).await?;

                    // Link matching collection_parts by TMDB movie ID if present.
                    for (provider, val) in &ext_ids {
                        if *provider == ExternalIdProvider::TmdbMovie
                            && let Ok(tmdb_movie_id) = val.parse::<i32>()
                        {
                            let matching_parts = collection_parts::Entity::find()
                                .filter(collection_parts::Column::TmdbMovieId.eq(tmdb_movie_id))
                                .all(tx)
                                .await?;
                            for part in matching_parts {
                                if part.media_item_id != Some(item_id) {
                                    let cid = part.collection_id;
                                    let mut active_part: collection_parts::ActiveModel = part.into();
                                    active_part.media_item_id = Set(Some(item_id));
                                    active_part.update(tx).await?;
                                    if collection_id.is_none()
                                        && let Some(item_row) =
                                            media_items::Entity::find_by_id(item_id).one(tx).await?
                                    {
                                        let mut active_item: media_items::ActiveModel =
                                            item_row.into();
                                        active_item.collection_id = Set(Some(cid));
                                        active_item.update(tx).await?;
                                    }
                                }
                            }
                        }
                    }

                    Ok::<_, CoreError>((item_id, created))
                })
            })
            .await?;

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: MediaItemId::new(item_id),
            reason: if was_created {
                "catalog.movie_created".to_string()
            } else {
                "catalog.movie_updated".to_string()
            },
        });

        self.get_item(MediaItemId::new(item_id)).await
    }

    pub async fn upsert_series(
        &self,
        input: UpsertSeriesInput,
    ) -> Result<MediaItemDetail, CoreError> {
        if input.media_type == MediaType::Movie {
            return Err(CoreError::validation(
                "upsert_series requires media_type 'series' or 'anime'",
                Some("media_type"),
            ));
        }
        let title = validate_title(&input.title)?;
        let sort_title = compute_sort_title(&title);
        let ext_ids = normalize_external_ids(&input.external_ids)?;
        let aliases = normalize_aliases(&input.aliases);
        let genre_names = normalize_genres(&input.genres);
        let now = Utc::now().fixed_offset();

        let (item_id, was_created) = self
            .db
            .write_tx(|tx| {
                let input = input.clone();
                let title = title.clone();
                let sort_title = sort_title.clone();
                let ext_ids = ext_ids.clone();
                let aliases = aliases.clone();
                let genre_names = genre_names.clone();
                Box::pin(async move {
                    let resolved_id =
                        resolve_existing_item_id(tx, input.media_type, &ext_ids).await?;
                    let status = input
                        .status
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("unknown")
                        .chars()
                        .take(32)
                        .collect::<String>();

                    let (item_id, created) = if let Some(eid) = resolved_id {
                        let existing = media_items::Entity::find_by_id(eid)
                            .one(tx)
                            .await?
                            .ok_or_else(|| CoreError::NotFound("Media item vanished".to_string()))?;
                        if existing.media_type != input.media_type.as_str() {
                            let target_count = version_targets::Entity::find()
                                .filter(version_targets::Column::MediaItemId.eq(eid))
                                .count(tx)
                                .await?;
                            if target_count > 0 {
                                return Err(CoreError::Conflict(format!(
                                    "Cannot change media_type from '{}' to '{}' while {} version target(s) exist",
                                    existing.media_type,
                                    input.media_type.as_str(),
                                    target_count
                                )));
                            }
                        }
                        let mut active: media_items::ActiveModel = existing.into();
                        active.media_type = Set(input.media_type.as_str().to_string());
                        active.title = Set(title);
                        active.sort_title = Set(sort_title);
                        active.year = Set(input.year);
                        active.overview = Set(input.overview);
                        active.status = Set(status);
                        active.poster_url = Set(input.poster_url);
                        active.backdrop_url = Set(input.backdrop_url);
                        active.runtime_mins = Set(input.runtime_mins);
                        active.content_rating = Set(clean_opt_len(input.content_rating, 32));
                        active.original_language = Set(clean_opt_len(input.original_language, 32));
                        if input.synced_now {
                            active.last_metadata_sync_at = Set(Some(now));
                        }
                        active.updated_at = Set(now);
                        active.update(tx).await.map_err(map_catalog_db_err)?;
                        (eid, false)
                    } else {
                        let inserted = media_items::ActiveModel {
                            media_type: Set(input.media_type.as_str().to_string()),
                            title: Set(title),
                            sort_title: Set(sort_title),
                            year: Set(input.year),
                            overview: Set(input.overview),
                            status: Set(status),
                            poster_url: Set(input.poster_url),
                            backdrop_url: Set(input.backdrop_url),
                            runtime_mins: Set(input.runtime_mins),
                            content_rating: Set(clean_opt_len(input.content_rating, 32)),
                            original_language: Set(clean_opt_len(input.original_language, 32)),
                            collection_id: Set(None),
                            last_metadata_sync_at: Set(input.synced_now.then_some(now)),
                            created_at: Set(now),
                            updated_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await
                        .map_err(map_catalog_db_err)?;
                        (inserted.id, true)
                    };

                    if let Some(existing_sd) =
                        series_details::Entity::find_by_id(item_id).one(tx).await?
                    {
                        let mut active: series_details::ActiveModel = existing_sd.into();
                        active.series_type = Set(input.series_type.as_str().to_string());
                        active.broadcast_type = Set(clean_opt_len(input.broadcast_type, 32));
                        active.network_name = Set(clean_opt_len(input.network_name, 128));
                        active.episode_ordering = Set(input.episode_ordering.as_str().to_string());
                        active.tmdb_episode_group_id =
                            Set(clean_opt_len(input.tmdb_episode_group_id, 64));
                        active.update(tx).await?;
                    } else {
                        series_details::ActiveModel {
                            media_item_id: Set(item_id),
                            series_type: Set(input.series_type.as_str().to_string()),
                            broadcast_type: Set(clean_opt_len(input.broadcast_type, 32)),
                            network_name: Set(clean_opt_len(input.network_name, 128)),
                            episode_ordering: Set(input.episode_ordering.as_str().to_string()),
                            tmdb_episode_group_id: Set(clean_opt_len(
                                input.tmdb_episode_group_id,
                                64,
                            )),
                        }
                        .insert(tx)
                        .await?;
                    }

                    sync_external_ids(tx, item_id, &ext_ids).await?;
                    sync_aliases(tx, item_id, &aliases).await?;
                    sync_genres(tx, item_id, &genre_names).await?;

                    Ok::<_, CoreError>((item_id, created))
                })
            })
            .await?;

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: MediaItemId::new(item_id),
            reason: if was_created {
                "catalog.series_created".to_string()
            } else {
                "catalog.series_updated".to_string()
            },
        });

        self.get_item(MediaItemId::new(item_id)).await
    }

    /// Updates an existing media item by its exact `MediaItemId` without altering
    /// `last_metadata_sync_at` or risking duplicate creation for unmatched items.
    pub async fn update_media_item(
        &self,
        id: MediaItemId,
        input: UpdateMediaItemInput,
    ) -> Result<MediaItemDetail, CoreError> {
        let clean_title = input
            .title
            .as_deref()
            .map(validate_title)
            .transpose()?;
        let clean_aliases = input.aliases.as_deref().map(normalize_aliases);
        let now = Utc::now().fixed_offset();

        self.db
            .write_tx(|tx| {
                let input = input.clone();
                let clean_title = clean_title.clone();
                let clean_aliases = clean_aliases.clone();
                Box::pin(async move {
                    let Some(existing) = media_items::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Media item {} not found",
                            id.as_i64()
                        )));
                    };
                    let existing_mt = existing
                        .media_type
                        .parse::<MediaType>()
                        .unwrap_or(MediaType::Movie);
                    let is_movie = existing_mt == MediaType::Movie;

                    let mut active: media_items::ActiveModel = existing.into();
                    if let Some(new_mt) = input.media_type
                        && new_mt != existing_mt
                    {
                        if is_movie || new_mt == MediaType::Movie {
                            return Err(CoreError::validation(
                                "media_type can only be switched between series and anime",
                                Some("media_type"),
                            ));
                        }
                        active.media_type = Set(new_mt.as_str().to_string());
                    }
                    if let Some(title) = clean_title {
                        let sort_title = compute_sort_title(&title);
                        active.title = Set(title);
                        active.sort_title = Set(sort_title);
                    }
                    if let Some(year) = input.year {
                        active.year = Set(year);
                    }
                    if let Some(overview) = input.overview {
                        let cleaned = overview
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        active.overview = Set(cleaned);
                    }
                    if let Some(status_opt) = input.status {
                        let status = status_opt
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or("unknown")
                            .chars()
                            .take(32)
                            .collect::<String>();
                        active.status = Set(status);
                    }
                    if let Some(poster) = input.poster_url {
                        active.poster_url = Set(clean_opt_len(poster, 1024));
                    }
                    if let Some(backdrop) = input.backdrop_url {
                        active.backdrop_url = Set(clean_opt_len(backdrop, 1024));
                    }
                    if let Some(runtime) = input.runtime_mins {
                        if let Some(r) = runtime
                            && r < 0
                        {
                            return Err(CoreError::validation(
                                "runtime_mins cannot be negative",
                                Some("runtime_mins"),
                            ));
                        }
                        active.runtime_mins = Set(runtime);
                    }
                    if let Some(cr) = input.content_rating {
                        active.content_rating = Set(clean_opt_len(cr, 32));
                    }
                    if let Some(lang) = input.original_language {
                        active.original_language = Set(clean_opt_len(lang, 16));
                    }
                    active.updated_at = Set(now);
                    active.update(tx).await.map_err(map_catalog_db_err)?;

                    if is_movie {
                        if input.in_cinemas_date.is_some()
                            || input.digital_release_date.is_some()
                            || input.physical_release_date.is_some()
                        {
                            if let Some(existing_md) =
                                movie_details::Entity::find_by_id(id.as_i64())
                                    .one(tx)
                                    .await?
                            {
                                let mut md: movie_details::ActiveModel = existing_md.into();
                                if let Some(v) = input.in_cinemas_date {
                                    md.in_cinemas_date = Set(clean_opt_len(v, 32));
                                }
                                if let Some(v) = input.digital_release_date {
                                    md.digital_release_date = Set(clean_opt_len(v, 32));
                                }
                                if let Some(v) = input.physical_release_date {
                                    md.physical_release_date = Set(clean_opt_len(v, 32));
                                }
                                md.update(tx).await?;
                            } else {
                                movie_details::ActiveModel {
                                    media_item_id: Set(id.as_i64()),
                                    in_cinemas_date: Set(clean_opt_len(
                                        input.in_cinemas_date.flatten(),
                                        32,
                                    )),
                                    digital_release_date: Set(clean_opt_len(
                                        input.digital_release_date.flatten(),
                                        32,
                                    )),
                                    physical_release_date: Set(clean_opt_len(
                                        input.physical_release_date.flatten(),
                                        32,
                                    )),
                                }
                                .insert(tx)
                                .await?;
                            }
                        }
                    } else if input.series_type.is_some()
                        || input.episode_ordering.is_some()
                        || input.tmdb_episode_group_id.is_some()
                        || input.network_name.is_some()
                        || input.broadcast_type.is_some()
                    {
                        if let Some(existing_sd) =
                            series_details::Entity::find_by_id(id.as_i64())
                                .one(tx)
                                .await?
                        {
                            let mut sd: series_details::ActiveModel = existing_sd.into();
                            if let Some(st) = input.series_type {
                                sd.series_type = Set(st.as_str().to_string());
                            }
                            if let Some(eo) = input.episode_ordering {
                                sd.episode_ordering = Set(eo.as_str().to_string());
                            }
                            if let Some(eg) = input.tmdb_episode_group_id {
                                sd.tmdb_episode_group_id = Set(clean_opt_len(eg, 64));
                            }
                            if let Some(net) = input.network_name {
                                sd.network_name = Set(clean_opt_len(net, 128));
                            }
                            if let Some(bt) = input.broadcast_type {
                                sd.broadcast_type = Set(clean_opt_len(bt, 64));
                            }
                            sd.update(tx).await?;
                        } else {
                            series_details::ActiveModel {
                                media_item_id: Set(id.as_i64()),
                                series_type: Set(input
                                    .series_type
                                    .unwrap_or(SeriesType::Standard)
                                    .as_str()
                                    .to_string()),
                                broadcast_type: Set(clean_opt_len(
                                    input.broadcast_type.flatten(),
                                    64,
                                )),
                                network_name: Set(clean_opt_len(
                                    input.network_name.flatten(),
                                    128,
                                )),
                                episode_ordering: Set(input
                                    .episode_ordering
                                    .unwrap_or(EpisodeOrdering::TmdbAired)
                                    .as_str()
                                    .to_string()),
                                tmdb_episode_group_id: Set(clean_opt_len(
                                    input.tmdb_episode_group_id.flatten(),
                                    64,
                                )),
                            }
                            .insert(tx)
                            .await?;
                        }
                    }

                    if let Some(aliases) = clean_aliases {
                        replace_aliases(tx, id.as_i64(), &aliases).await?;
                    }
                    if let Some(genres) = input.genres {
                        let cleaned_genres: Vec<String> = genres
                            .into_iter()
                            .map(|g| g.trim().chars().take(64).collect::<String>())
                            .filter(|g| !g.is_empty())
                            .collect();
                        sync_genres(tx, id.as_i64(), &cleaned_genres).await?;
                    }

                    Ok::<(), CoreError>(())
                })
            })
            .await?;

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: id,
            reason: "media.updated".to_string(),
        });

        self.get_item(id).await
    }

    /// Upsert seasons and episodes for a series/anime, preserving existing PKs, backfilling
    /// missing `version_target_episodes` using each target's `monitor_preset`, and recomputing
    /// `version_targets` rollups inside the same write transaction.
    pub async fn sync_seasons_and_episodes(
        &self,
        media_item_id: MediaItemId,
        seasons_in: Vec<UpsertSeasonInput>,
        quality: Option<&QualityService>,
    ) -> Result<EpisodeSyncSummary, CoreError> {
        let preloaded_ruleset = match quality {
            Some(qs) => Some(qs.compiled_ruleset().await?),
            None => None,
        };

        let now_utc = Utc::now();
        let summary = self
            .db
            .write_tx(|tx| {
                let seasons_in = seasons_in.clone();
                let preloaded_ruleset = preloaded_ruleset.clone();
                Box::pin(async move {
                    let Some(item) = media_items::Entity::find_by_id(media_item_id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Media item {} not found",
                            media_item_id.as_i64()
                        )));
                    };
                    if item.media_type == "movie" {
                        return Err(CoreError::validation(
                            "Cannot sync seasons/episodes for a movie media item",
                            Some("media_item_id"),
                        ));
                    }

                    let existing_seasons = seasons::Entity::find()
                        .filter(seasons::Column::MediaItemId.eq(media_item_id.as_i64()))
                        .all(tx)
                        .await?;
                    let mut season_by_num: HashMap<i32, seasons::Model> = existing_seasons
                        .into_iter()
                        .map(|s| (s.season_number, s))
                        .collect();

                    let existing_episodes = episodes::Entity::find()
                        .filter(episodes::Column::MediaItemId.eq(media_item_id.as_i64()))
                        .all(tx)
                        .await?;
                    let mut episode_by_key: HashMap<(i32, i32), episodes::Model> = existing_episodes
                        .into_iter()
                        .map(|e| ((e.season_number, e.episode_number), e))
                        .collect();

                    let mut seasons_upserted = 0usize;
                    let mut episodes_upserted = 0usize;
                    let mut new_episodes: Vec<episodes::ActiveModel> = Vec::new();
                    let mut queued_new_ep_keys: BTreeSet<(i32, i32)> = BTreeSet::new();

                    for season_in in seasons_in {
                        let season_row = if let Some(existing_s) =
                            season_by_num.remove(&season_in.season_number)
                        {
                            let mut active: seasons::ActiveModel = existing_s.into();
                            active.name = Set(clean_opt_len(season_in.name, 255));
                            active.overview = Set(season_in.overview);
                            active.poster_url = Set(season_in.poster_url);
                            active.air_date = Set(clean_opt_len(season_in.air_date, 32));
                            let updated = active.update(tx).await?;
                            season_by_num.insert(updated.season_number, updated.clone());
                            updated
                        } else {
                            let inserted = seasons::ActiveModel {
                                media_item_id: Set(media_item_id.as_i64()),
                                season_number: Set(season_in.season_number),
                                name: Set(clean_opt_len(season_in.name, 255)),
                                overview: Set(season_in.overview),
                                poster_url: Set(season_in.poster_url),
                                air_date: Set(clean_opt_len(season_in.air_date, 32)),
                                ..Default::default()
                            }
                            .insert(tx)
                            .await?;
                            season_by_num.insert(inserted.season_number, inserted.clone());
                            inserted
                        };
                        seasons_upserted += 1;

                        for ep_in in season_in.episodes {
                            let air_ts = ep_in.air_timestamp.map(|ts| ts.fixed_offset());
                            let ep_key = (season_in.season_number, ep_in.episode_number);
                            if let Some(ep) = episode_by_key.remove(&ep_key) {
                                let mut active: episodes::ActiveModel = ep.into();
                                active.season_id = Set(season_row.id);
                                if ep_in.absolute_number.is_some() {
                                    active.absolute_number = Set(ep_in.absolute_number);
                                }
                                if ep_in.scene_season_number.is_some() {
                                    active.scene_season_number = Set(ep_in.scene_season_number);
                                }
                                if ep_in.scene_episode_number.is_some() {
                                    active.scene_episode_number = Set(ep_in.scene_episode_number);
                                }
                                if ep_in.scene_absolute_number.is_some() {
                                    active.scene_absolute_number = Set(ep_in.scene_absolute_number);
                                }
                                active.title = Set(clean_opt_len(ep_in.title, 255));
                                active.overview = Set(ep_in.overview);
                                active.air_date = Set(clean_opt_len(ep_in.air_date, 32));
                                if air_ts.is_some() {
                                    active.air_timestamp = Set(air_ts);
                                }
                                active.runtime_mins = Set(ep_in.runtime_mins);
                                let updated = active.update(tx).await?;
                                episode_by_key.insert(ep_key, updated);
                                episodes_upserted += 1;
                            } else if queued_new_ep_keys.insert(ep_key) {
                                new_episodes.push(episodes::ActiveModel {
                                    media_item_id: Set(media_item_id.as_i64()),
                                    season_id: Set(season_row.id),
                                    season_number: Set(season_in.season_number),
                                    episode_number: Set(ep_in.episode_number),
                                    absolute_number: Set(ep_in.absolute_number),
                                    scene_season_number: Set(ep_in.scene_season_number),
                                    scene_episode_number: Set(ep_in.scene_episode_number),
                                    scene_absolute_number: Set(ep_in.scene_absolute_number),
                                    title: Set(clean_opt_len(ep_in.title, 255)),
                                    overview: Set(ep_in.overview),
                                    air_date: Set(clean_opt_len(ep_in.air_date, 32)),
                                    air_timestamp: Set(air_ts),
                                    runtime_mins: Set(ep_in.runtime_mins),
                                    ..Default::default()
                                });
                                episodes_upserted += 1;
                            }
                        }
                    }

                    if !new_episodes.is_empty() {
                        for chunk in new_episodes.chunks(CATALOG_BATCH_CHUNK_SIZE) {
                            episodes::Entity::insert_many(chunk.to_vec())
                                .exec(tx)
                                .await?;
                        }
                    }

                    // Reconcile missing version_target_episodes and rollups for all targets on this item.
                    let all_episodes = episodes::Entity::find()
                        .filter(episodes::Column::MediaItemId.eq(media_item_id.as_i64()))
                        .all(tx)
                        .await?;
                    let latest_season = all_episodes
                        .iter()
                        .map(|e| e.season_number)
                        .filter(|&s| s > 0)
                        .max();

                    let targets = version_targets::Entity::find()
                        .filter(version_targets::Column::MediaItemId.eq(media_item_id.as_i64()))
                        .all(tx)
                        .await?;

                    let ruleset = if let Some(rs) = preloaded_ruleset {
                        Some(rs)
                    } else if targets.iter().any(|t| t.quality_profile_id.is_some()) {
                        Some(Arc::new(load_compiled_ruleset_from_db(tx).await?))
                    } else {
                        None
                    };
                    let mut profiles_cache: HashMap<i64, Option<QualityProfile>> = HashMap::new();

                    let mut target_episodes_added = 0usize;
                    let mut targets_recomputed = 0usize;

                    for target in targets {
                        let existing_vte_ids: BTreeSet<i64> = version_target_episodes::Entity::find()
                            .filter(
                                version_target_episodes::Column::VersionTargetId.eq(target.id),
                            )
                            .all(tx)
                            .await?
                            .into_iter()
                            .map(|r| r.episode_id)
                            .collect();

                        let preset = target
                            .monitor_preset
                            .parse::<MonitorPreset>()
                            .unwrap_or(MonitorPreset::All);

                        let mut new_vtes: Vec<version_target_episodes::ActiveModel> = Vec::new();
                        for ep in &all_episodes {
                            if existing_vte_ids.contains(&ep.id) {
                                continue;
                            }
                            let monitored = evaluate_monitor_preset(
                                preset,
                                ep.season_number,
                                ep.episode_number,
                                ep.air_date.as_deref(),
                                ep.air_timestamp.map(|ts| ts.with_timezone(&Utc)),
                                false,
                                latest_season,
                                now_utc,
                            );
                            new_vtes.push(version_target_episodes::ActiveModel {
                                version_target_id: Set(target.id),
                                episode_id: Set(ep.id),
                                monitored: Set(monitored),
                                has_file: Set(false),
                                cutoff_met: Set(false),
                            });
                        }
                        if !new_vtes.is_empty() {
                            target_episodes_added += new_vtes.len();
                            for chunk in new_vtes.chunks(CATALOG_BATCH_CHUNK_SIZE) {
                                version_target_episodes::Entity::insert_many(chunk.to_vec())
                                    .exec(tx)
                                    .await?;
                            }
                        }

                        let profile_opt = if let Some(pid) = target.quality_profile_id {
                            if let Some(cached) = profiles_cache.get(&pid) {
                                cached.as_ref()
                            } else {
                                let loaded = load_domain_quality_profile_in_tx(
                                    tx,
                                    QualityProfileId::new(pid),
                                )
                                .await?;
                                profiles_cache.insert(pid, loaded);
                                profiles_cache.get(&pid).and_then(|o| o.as_ref())
                            }
                        } else {
                            None
                        };
                        recompute_target_rollups(
                            tx,
                            VersionTargetId::new(target.id),
                            profile_opt,
                            ruleset.as_deref(),
                        )
                        .await?;
                        targets_recomputed += 1;
                    }

                    Ok::<_, CoreError>(EpisodeSyncSummary {
                        media_item_id,
                        seasons_upserted,
                        episodes_upserted,
                        target_episodes_added,
                        targets_recomputed,
                    })
                })
            })
            .await?;

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id,
            reason: "catalog.episodes_synced".to_string(),
        });

        Ok(summary)
    }

    pub async fn apply_anime_episode_correlation(
        &self,
        media_item_id: MediaItemId,
        xem_mappings: &[XemEpisodeMapping],
        cours: &[AnimeCourAiring],
    ) -> Result<usize, CoreError> {
        let updated_count = self
            .db
            .write_tx(|tx| {
                let xem_mappings = xem_mappings.to_vec();
                let cours = cours.to_vec();
                Box::pin(async move {
                    let Some(_item) = media_items::Entity::find_by_id(media_item_id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Media item {} not found",
                            media_item_id.as_i64()
                        )));
                    };
                    let ep_rows = episodes::Entity::find()
                        .filter(episodes::Column::MediaItemId.eq(media_item_id.as_i64()))
                        .order_by_asc(episodes::Column::SeasonNumber)
                        .order_by_asc(episodes::Column::EpisodeNumber)
                        .all(tx)
                        .await?;
                    if ep_rows.is_empty() {
                        return Ok(0usize);
                    }

                    let keys: Vec<ShowEpisodeKey> = ep_rows
                        .iter()
                        .map(|e| ShowEpisodeKey {
                            season_number: e.season_number,
                            episode_number: e.episode_number,
                            existing_absolute: e.absolute_number,
                            has_air_timestamp: e.air_timestamp.is_some(),
                        })
                        .collect();

                    let correlated = correlate_anime_episodes(&keys, &xem_mappings, &cours);
                    let mut by_pair: HashMap<(i32, i32), &episodes::Model> =
                        HashMap::with_capacity(ep_rows.len());
                    for row in &ep_rows {
                        by_pair.insert((row.season_number, row.episode_number), row);
                    }

                    let mut updates = 0usize;
                    for upd in correlated {
                        let Some(&orig) = by_pair.get(&(upd.season_number, upd.episode_number))
                        else {
                            continue;
                        };
                        let next_abs = upd.absolute_number.or(orig.absolute_number);
                        let next_scene_s = upd.scene_season.or(orig.scene_season_number);
                        let next_scene_e = upd.scene_episode.or(orig.scene_episode_number);
                        let next_scene_abs = upd.scene_absolute.or(orig.scene_absolute_number);
                        let next_air = upd
                            .air_timestamp
                            .map(|ts| ts.fixed_offset())
                            .or(orig.air_timestamp);

                        if (
                            orig.absolute_number,
                            orig.scene_season_number,
                            orig.scene_episode_number,
                            orig.scene_absolute_number,
                            orig.air_timestamp,
                        ) != (
                            next_abs,
                            next_scene_s,
                            next_scene_e,
                            next_scene_abs,
                            next_air,
                        ) {
                            let mut active: episodes::ActiveModel = orig.clone().into();
                            active.absolute_number = Set(next_abs);
                            active.scene_season_number = Set(next_scene_s);
                            active.scene_episode_number = Set(next_scene_e);
                            active.scene_absolute_number = Set(next_scene_abs);
                            active.air_timestamp = Set(next_air);
                            active.update(tx).await?;
                            updates += 1;
                        }
                    }

                    Ok::<_, CoreError>(updates)
                })
            })
            .await?;

        if updated_count > 0 {
            self.events.publish(DomainEvent::MediaUpdated {
                media_item_id,
                reason: "catalog.anime_correlated".to_string(),
            });
        }
        Ok(updated_count)
    }

    pub async fn get_item(&self, id: MediaItemId) -> Result<MediaItemDetail, CoreError> {
        let conn = self.db.read().conn();
        let Some(row) = media_items::Entity::find_by_id(id.as_i64())
            .one(conn)
            .await?
        else {
            return Err(CoreError::NotFound(format!(
                "Media item {} not found",
                id.as_i64()
            )));
        };
        hydrate_media_item_detail(conn, row).await
    }

    pub async fn find_by_external_id(
        &self,
        provider: ExternalIdProvider,
        external_id: &str,
    ) -> Result<Option<MediaItemDetail>, CoreError> {
        let clean = external_id.trim();
        if clean.is_empty() {
            return Ok(None);
        }
        let conn = self.db.read().conn();
        let Some(mapping) = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::Provider.eq(provider.as_str()))
            .filter(media_external_ids::Column::ExternalId.eq(clean))
            .one(conn)
            .await?
        else {
            return Ok(None);
        };
        self.get_item(MediaItemId::new(mapping.media_item_id))
            .await
            .map(Some)
    }

    pub async fn list_items(
        &self,
        filter: MediaCatalogFilter,
        page: PageRequest,
    ) -> Result<Paginated<MediaItemSummary>, CoreError> {
        let conn = self.db.read().conn();
        let norm = page.normalized();
        let mut cond = Condition::all();

        if let Some(mt) = filter.media_type {
            cond = cond.add(media_items::Column::MediaType.eq(mt.as_str()));
        }
        if let Some(year) = filter.year {
            cond = cond.add(media_items::Column::Year.eq(year));
        }
        if let Some(cid) = filter.collection_id {
            cond = cond.add(media_items::Column::CollectionId.eq(cid.as_i64()));
        }
        if let Some(search) = filter
            .search
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let escaped = escape_like_literal(&search.to_lowercase());
            let pattern = format!("%{escaped}%");
            let alias_subquery = Query::select()
                .column(media_aliases::Column::MediaItemId)
                .from(media_aliases::Entity)
                .and_where(
                    Expr::expr(Func::lower(Expr::col(
                        media_aliases::Column::NormalizedAlias,
                    )))
                    .like(LikeExpr::new(&pattern).escape('\\')),
                )
                .to_owned();
            cond = cond.add(
                Condition::any()
                    .add(
                        Expr::expr(Func::lower(Expr::col(media_items::Column::Title)))
                            .like(LikeExpr::new(&pattern).escape('\\')),
                    )
                    .add(
                        Expr::expr(Func::lower(Expr::col(media_items::Column::SortTitle)))
                            .like(LikeExpr::new(&pattern).escape('\\')),
                    )
                    .add(media_items::Column::Id.in_subquery(alias_subquery)),
            );
        }
        if let Some(genre) = filter
            .genre
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let lower_genre = genre.to_lowercase();
            let genre_subquery = Query::select()
                .column(media_item_genres::Column::MediaItemId)
                .from(media_item_genres::Entity)
                .inner_join(
                    genres::Entity,
                    Expr::col((media_item_genres::Entity, media_item_genres::Column::GenreId))
                        .equals((genres::Entity, genres::Column::Id)),
                )
                .and_where(
                    Expr::expr(Func::lower(Expr::col((genres::Entity, genres::Column::Name))))
                        .eq(lower_genre),
                )
                .to_owned();
            cond = cond.add(media_items::Column::Id.in_subquery(genre_subquery));
        }

        let total = media_items::Entity::find()
            .filter(cond.clone())
            .count(conn)
            .await?;
        let rows = media_items::Entity::find()
            .filter(cond)
            .order_by_asc(media_items::Column::SortTitle)
            .order_by_asc(media_items::Column::Id)
            .offset(norm.offset)
            .limit(norm.page_size)
            .all(conn)
            .await?;

        let items = rows.into_iter().map(model_to_item_summary).collect();
        Ok(Paginated::new(items, norm, total))
    }

    pub async fn list_genres(&self) -> Result<Vec<GenreView>, CoreError> {
        let rows = genres::Entity::find()
            .order_by_asc(genres::Column::Name)
            .all(self.db.read().conn())
            .await?;
        Ok(rows
            .into_iter()
            .map(|g| GenreView {
                id: GenreId::new(g.id),
                name: g.name,
            })
            .collect())
    }

    pub async fn upsert_collection(
        &self,
        input: UpsertCollectionInput,
    ) -> Result<CollectionDetail, CoreError> {
        let title = input.title.trim().to_string();
        if title.is_empty() || title.len() > 255 {
            return Err(CoreError::validation(
                "Collection title must be between 1 and 255 characters",
                Some("title"),
            ));
        }
        if input.tmdb_id <= 0 {
            return Err(CoreError::validation(
                "Collection tmdb_id must be positive",
                Some("tmdb_id"),
            ));
        }
        let now = Utc::now().fixed_offset();

        let cid = self
            .db
            .write_tx(|tx| {
                let input = input.clone();
                let title = title.clone();
                Box::pin(async move {
                    let existing = collections::Entity::find()
                        .filter(collections::Column::TmdbId.eq(input.tmdb_id))
                        .one(tx)
                        .await?;
                    let cid = if let Some(col) = existing {
                        let mut active: collections::ActiveModel = col.into();
                        active.title = Set(title);
                        active.overview = Set(input.overview);
                        active.poster_url = Set(input.poster_url);
                        active.backdrop_url = Set(input.backdrop_url);
                        active.last_synced_at = Set(Some(now));
                        active.updated_at = Set(now);
                        active.update(tx).await?.id
                    } else {
                        collections::ActiveModel {
                            tmdb_id: Set(input.tmdb_id),
                            title: Set(title),
                            overview: Set(input.overview),
                            poster_url: Set(input.poster_url),
                            backdrop_url: Set(input.backdrop_url),
                            monitored: Set(false),
                            library_id: Set(None),
                            root_folder_id: Set(None),
                            quality_profile_id: Set(None),
                            minimum_availability: Set(
                                MinimumAvailability::Released.as_str().to_string()
                            ),
                            search_on_add: Set(false),
                            last_synced_at: Set(Some(now)),
                            created_at: Set(now),
                            updated_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?
                        .id
                    };

                    // Resolve matching movies already in the catalog by tmdb_movie ID.
                    let part_ids_str: Vec<String> = input
                        .parts
                        .iter()
                        .filter(|p| p.tmdb_movie_id > 0)
                        .map(|p| p.tmdb_movie_id.to_string())
                        .collect();
                    let mut tmdb_to_item: HashMap<i32, i64> = HashMap::new();
                    if !part_ids_str.is_empty() {
                        let ext_rows = media_external_ids::Entity::find()
                            .filter(
                                media_external_ids::Column::Provider
                                    .eq(ExternalIdProvider::TmdbMovie.as_str()),
                            )
                            .filter(media_external_ids::Column::ExternalId.is_in(part_ids_str))
                            .all(tx)
                            .await?;
                        for row in ext_rows {
                            if let Ok(tmdb_num) = row.external_id.parse::<i32>() {
                                tmdb_to_item.insert(tmdb_num, row.media_item_id);
                            }
                        }
                    }

                    collection_parts::Entity::delete_many()
                        .filter(collection_parts::Column::CollectionId.eq(cid))
                        .exec(tx)
                        .await?;

                    let mut seen_parts = BTreeSet::new();
                    let mut matched_item_ids: BTreeSet<i64> = BTreeSet::new();
                    for part in input.parts {
                        if part.tmdb_movie_id <= 0 || !seen_parts.insert(part.tmdb_movie_id) {
                            continue;
                        }
                        let part_title = part.title.trim();
                        if part_title.is_empty() {
                            continue;
                        }
                        let matched_item_id = tmdb_to_item.get(&part.tmdb_movie_id).copied();
                        if let Some(mid) = matched_item_id {
                            matched_item_ids.insert(mid);
                        }
                        collection_parts::ActiveModel {
                            collection_id: Set(cid),
                            tmdb_movie_id: Set(part.tmdb_movie_id),
                            title: Set(part_title.chars().take(255).collect()),
                            year: Set(part.year),
                            poster_url: Set(part.poster_url),
                            release_date: Set(clean_opt_len(part.release_date, 32)),
                            media_item_id: Set(matched_item_id),
                        }
                        .insert(tx)
                        .await?;
                    }

                    let mut clear_stale = media_items::Entity::update_many()
                        .col_expr(
                            media_items::Column::CollectionId,
                            Expr::value(Option::<i64>::None),
                        )
                        .filter(media_items::Column::CollectionId.eq(cid));
                    if !matched_item_ids.is_empty() {
                        let keep: Vec<i64> = matched_item_ids.iter().copied().collect();
                        clear_stale = clear_stale.filter(media_items::Column::Id.is_not_in(keep));
                    }
                    clear_stale.exec(tx).await?;

                    if !matched_item_ids.is_empty() {
                        let matched_vec: Vec<i64> = matched_item_ids.into_iter().collect();
                        for chunk in matched_vec.chunks(CATALOG_BATCH_CHUNK_SIZE) {
                            media_items::Entity::update_many()
                                .col_expr(media_items::Column::CollectionId, Expr::value(Some(cid)))
                                .filter(media_items::Column::Id.is_in(chunk.to_vec()))
                                .exec(tx)
                                .await?;
                        }

                        // Inherit default library / root folder / profile from the first matched
                        // movie's version target when the collection has no library assigned yet.
                        if let Some(col_row) = collections::Entity::find_by_id(cid).one(tx).await?
                            && col_row.library_id.is_none()
                            && let Some(vt) = version_targets::Entity::find()
                                .filter(version_targets::Column::MediaItemId.is_in(matched_vec))
                                .order_by_asc(version_targets::Column::Id)
                                .one(tx)
                                .await?
                        {
                            let mut active_col: collections::ActiveModel = col_row.into();
                            active_col.library_id = Set(Some(vt.library_id));
                            active_col.root_folder_id = Set(Some(vt.root_folder_id));
                            if active_col.quality_profile_id.as_ref().is_none() {
                                active_col.quality_profile_id = Set(vt.quality_profile_id);
                            }
                            active_col.update(tx).await?;
                        }
                    }

                    Ok::<_, CoreError>(CollectionId::new(cid))
                })
            })
            .await?;

        self.get_collection(cid).await
    }

    /// Fetches collection details from TMDB and upserts the collection + parts + movie links.
    pub async fn sync_collection_from_tmdb(
        &self,
        tmdb: &TmdbClient,
        collection_tmdb_id: i32,
    ) -> Result<CollectionDetail, CoreError> {
        let details = tmdb
            .collection_details(collection_tmdb_id)
            .await
            .map_err(|e| CoreError::External(e.to_string()))?;
        let parts: Vec<UpsertCollectionPartInput> = details
            .parts
            .into_iter()
            .map(|p| UpsertCollectionPartInput {
                tmdb_movie_id: p.tmdb_id,
                title: p.title,
                year: p.year,
                poster_url: p.poster_url,
                release_date: p.release_date,
            })
            .collect();
        self.upsert_collection(UpsertCollectionInput {
            tmdb_id: details.tmdb_id,
            title: details.title,
            overview: details.overview,
            poster_url: details.poster_url,
            backdrop_url: details.backdrop_url,
            parts,
        })
        .await
    }

    /// Ensures a TMDB collection exists locally (fetching from TMDB only if not yet synced).
    pub async fn ensure_collection_from_tmdb(
        &self,
        tmdb: &TmdbClient,
        collection_tmdb_id: i32,
    ) -> Result<CollectionId, CoreError> {
        let existing = {
            let conn = self.db.read().conn();
            collections::Entity::find()
                .filter(collections::Column::TmdbId.eq(collection_tmdb_id))
                .one(conn)
                .await?
        };
        if let Some(col) = existing
            && col.last_synced_at.is_some()
        {
            return Ok(CollectionId::new(col.id));
        }
        let detail = self
            .sync_collection_from_tmdb(tmdb, collection_tmdb_id)
            .await?;
        Ok(detail.summary.id)
    }

    /// Refreshes a single local collection from TMDB by its local `CollectionId`.
    pub async fn sync_collection_by_id(
        &self,
        tmdb: &TmdbClient,
        id: CollectionId,
    ) -> Result<CollectionDetail, CoreError> {
        let tmdb_id = {
            let conn = self.db.read().conn();
            let Some(row) = collections::Entity::find_by_id(id.as_i64())
                .one(conn)
                .await?
            else {
                return Err(CoreError::NotFound(format!(
                    "Collection {} not found",
                    id.as_i64()
                )));
            };
            row.tmdb_id
        };
        self.sync_collection_from_tmdb(tmdb, tmdb_id).await
    }

    /// Returns TMDB IDs of movies in the library that are not yet linked to a collection.
    pub async fn list_unlinked_movie_tmdb_ids(&self) -> Result<Vec<i32>, CoreError> {
        let conn = self.db.read().conn();
        let unlinked_ids: Vec<i64> = media_items::Entity::find()
            .select_only()
            .column(media_items::Column::Id)
            .filter(media_items::Column::MediaType.eq(MediaType::Movie.as_str()))
            .filter(media_items::Column::CollectionId.is_null())
            .into_tuple()
            .all(conn)
            .await?;
        if unlinked_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut tmdb_ids = BTreeSet::new();
        for chunk in unlinked_ids.chunks(CATALOG_BATCH_CHUNK_SIZE) {
            let rows = media_external_ids::Entity::find()
                .filter(
                    media_external_ids::Column::Provider
                        .eq(ExternalIdProvider::TmdbMovie.as_str()),
                )
                .filter(media_external_ids::Column::MediaItemId.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for row in rows {
                if let Ok(tid) = row.external_id.parse::<i32>()
                    && tid > 0
                {
                    tmdb_ids.insert(tid);
                }
            }
        }
        Ok(tmdb_ids.into_iter().collect())
    }

    pub async fn list_collections(
        &self,
        page: PageRequest,
    ) -> Result<Paginated<CollectionSummary>, CoreError> {
        let conn = self.db.read().conn();
        let norm = page.normalized();
        let total = collections::Entity::find().count(conn).await?;
        let rows = collections::Entity::find()
            .order_by_asc(collections::Column::Title)
            .order_by_asc(collections::Column::Id)
            .offset(norm.offset)
            .limit(norm.page_size)
            .all(conn)
            .await?;

        let mut parts_by_col = load_enriched_collection_parts_map(conn, &rows).await?;
        let items = rows
            .into_iter()
            .map(|c| {
                let parts = parts_by_col.remove(&c.id).unwrap_or_default();
                build_collection_summary(c, parts)
            })
            .collect();
        Ok(Paginated::new(items, norm, total))
    }

    pub async fn get_collection(&self, id: CollectionId) -> Result<CollectionDetail, CoreError> {
        let conn = self.db.read().conn();
        let Some(row) = collections::Entity::find_by_id(id.as_i64())
            .one(conn)
            .await?
        else {
            return Err(CoreError::NotFound(format!(
                "Collection {} not found",
                id.as_i64()
            )));
        };
        let mut parts_by_col =
            load_enriched_collection_parts_map(conn, std::slice::from_ref(&row)).await?;
        let parts = parts_by_col.remove(&row.id).unwrap_or_default();
        let summary = build_collection_summary(row, parts.clone());
        Ok(CollectionDetail { summary, parts })
    }

    pub async fn update_collection(
        &self,
        id: CollectionId,
        input: UpdateCollectionInput,
    ) -> Result<CollectionDetail, CoreError> {
        let now = Utc::now().fixed_offset();
        self.db
            .write_tx(|tx| {
                let input = input.clone();
                Box::pin(async move {
                    let Some(existing) = collections::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Collection {} not found",
                            id.as_i64()
                        )));
                    };
                    let eff_lib_id = match input.library_id {
                        Some(lid_opt) => lid_opt.map(LibraryId::as_i64),
                        None => existing.library_id,
                    };
                    let eff_rf_id = match input.root_folder_id {
                        Some(rfid_opt) => rfid_opt.map(RootFolderId::as_i64),
                        None => existing.root_folder_id,
                    };
                    if let Some(lid) = eff_lib_id {
                        let Some(lib) = libraries::Entity::find_by_id(lid).one(tx).await? else {
                            return Err(CoreError::validation(
                                format!("Referenced library {lid} does not exist"),
                                Some("library_id"),
                            ));
                        };
                        if lib.media_type != MediaType::Movie.as_str() {
                            return Err(CoreError::validation(
                                format!(
                                    "Collection library must have media_type 'movie', got '{}'",
                                    lib.media_type
                                ),
                                Some("library_id"),
                            ));
                        }
                    }
                    if let Some(rfid) = eff_rf_id {
                        let Some(rf) = root_folders::Entity::find_by_id(rfid).one(tx).await?
                        else {
                            return Err(CoreError::validation(
                                format!("Referenced root folder {rfid} does not exist"),
                                Some("root_folder_id"),
                            ));
                        };
                        match eff_lib_id {
                            Some(lid) if rf.library_id != lid => {
                                return Err(CoreError::validation(
                                    "Collection root_folder_id does not belong to the configured library",
                                    Some("root_folder_id"),
                                ));
                            }
                            None => {
                                return Err(CoreError::validation(
                                    "Collection root_folder_id requires library_id to be set",
                                    Some("root_folder_id"),
                                ));
                            }
                            _ => {}
                        }
                    }

                    let mut active: collections::ActiveModel = existing.into();
                    if let Some(m) = input.monitored {
                        active.monitored = Set(m);
                    }
                    if let Some(lid) = input.library_id {
                        active.library_id = Set(lid.map(LibraryId::as_i64));
                    }
                    if let Some(rfid) = input.root_folder_id {
                        active.root_folder_id = Set(rfid.map(RootFolderId::as_i64));
                    }
                    if let Some(qpid) = input.quality_profile_id {
                        active.quality_profile_id = Set(qpid.map(QualityProfileId::as_i64));
                    }
                    if let Some(avail) = input.minimum_availability {
                        active.minimum_availability = Set(avail.as_str().to_string());
                    }
                    if let Some(s) = input.search_on_add {
                        active.search_on_add = Set(s);
                    }
                    active.updated_at = Set(now);
                    active.update(tx).await.map_err(|e| {
                        if is_foreign_key_violation(&e) {
                            CoreError::validation(
                                "Referenced library, root folder, or quality profile does not exist",
                                None::<&str>,
                            )
                        } else {
                            CoreError::from(e)
                        }
                    })?;
                    Ok::<_, CoreError>(())
                })
            })
            .await?;

        self.get_collection(id).await
    }

    pub async fn list_unmatched(
        &self,
        library_id: Option<LibraryId>,
    ) -> Result<UnmatchedSummaryView, CoreError> {
        let conn = self.db.read().conn();

        let all_libs = libraries::Entity::find().all(conn).await?;
        let lib_names: HashMap<i64, String> = all_libs
            .into_iter()
            .map(|l| (l.id, l.name))
            .collect();

        let mut target_q = version_targets::Entity::find();
        if let Some(lid) = library_id {
            target_q = target_q.filter(version_targets::Column::LibraryId.eq(lid.as_i64()));
        }
        let targets = target_q.all(conn).await?;
        if targets.is_empty() {
            return Ok(UnmatchedSummaryView {
                unmatched_items: Vec::new(),
                unmatched_files: Vec::new(),
                total_count: 0,
            });
        }

        let target_ids: Vec<i64> = targets.iter().map(|t| t.id).collect();
        let item_ids: Vec<i64> = targets
            .iter()
            .map(|t| t.media_item_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let items = media_items::Entity::find()
            .filter(media_items::Column::Id.is_in(item_ids.clone()))
            .all(conn)
            .await?;
        let item_map: HashMap<i64, media_items::Model> =
            items.into_iter().map(|m| (m.id, m)).collect();

        let ext_rows = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::MediaItemId.is_in(item_ids.clone()))
            .filter(
                media_external_ids::Column::Provider.is_in([
                    ExternalIdProvider::TmdbMovie.as_str(),
                    ExternalIdProvider::TmdbTv.as_str(),
                ]),
            )
            .all(conn)
            .await?;
        let mut tmdb_by_item: HashMap<i64, i32> = HashMap::new();
        for row in ext_rows {
            if let Ok(num) = row.external_id.parse::<i32>()
                && num > 0
            {
                tmdb_by_item.insert(row.media_item_id, num);
            }
        }

        let files = media_files::Entity::find()
            .filter(media_files::Column::VersionTargetId.is_in(target_ids))
            .all(conn)
            .await?;
        let file_ids: Vec<i64> = files.iter().map(|f| f.id).collect();
        let linked_file_ids: BTreeSet<i64> = if file_ids.is_empty() {
            BTreeSet::new()
        } else {
            media_file_episodes::Entity::find()
                .filter(media_file_episodes::Column::MediaFileId.is_in(file_ids))
                .all(conn)
                .await?
                .into_iter()
                .map(|r| r.media_file_id)
                .collect()
        };

        let mut files_by_target: HashMap<i64, Vec<&media_files::Model>> = HashMap::new();
        for f in &files {
            files_by_target.entry(f.version_target_id).or_default().push(f);
        }

        let mut targets_by_item: HashMap<i64, Vec<&version_targets::Model>> = HashMap::new();
        for t in &targets {
            targets_by_item.entry(t.media_item_id).or_default().push(t);
        }

        // 1. Unmatched titles (items with no TMDB ID)
        let mut unmatched_items = Vec::new();
        for (iid, item) in &item_map {
            if tmdb_by_item.contains_key(iid) {
                continue;
            }
            let Ok(media_type) = item.media_type.parse::<MediaType>() else {
                continue;
            };
            let item_targets = targets_by_item.get(iid);
            let first_target = item_targets.and_then(|v| v.first().copied());
            let mut file_count = 0i64;
            let mut total_size = 0i64;
            let mut sample_file = None;
            if let Some(ts) = item_targets {
                for t in ts {
                    if let Some(tfiles) = files_by_target.get(&t.id) {
                        file_count += tfiles.len() as i64;
                        for f in tfiles {
                            total_size += f.size_bytes;
                            if sample_file.is_none() {
                                sample_file = Some(f.relative_path.clone());
                            }
                        }
                    }
                }
            }
            unmatched_items.push(UnmatchedItemView {
                id: MediaItemId::new(*iid),
                title: item.title.clone(),
                year: item.year,
                media_type,
                library_id: first_target.map(|t| LibraryId::new(t.library_id)),
                library_name: first_target.and_then(|t| lib_names.get(&t.library_id).cloned()),
                folder_path: first_target.map(|t| t.folder_path.clone()),
                sample_file,
                file_count,
                total_size_bytes: total_size,
            });
        }
        unmatched_items.sort_by_cached_key(|a| a.title.to_lowercase());

        // 2. Unmatched episode files (series/anime files not linked to any episode)
        let target_map: HashMap<i64, &version_targets::Model> =
            targets.iter().map(|t| (t.id, t)).collect();
        let mut unmatched_files = Vec::new();
        for f in &files {
            if linked_file_ids.contains(&f.id) {
                continue;
            }
            let Some(t) = target_map.get(&f.version_target_id) else {
                continue;
            };
            let Some(item) = item_map.get(&t.media_item_id) else {
                continue;
            };
            let Ok(media_type) = item.media_type.parse::<MediaType>() else {
                continue;
            };
            if media_type == MediaType::Movie {
                continue;
            }
            unmatched_files.push(UnmatchedFileView {
                file_id: MediaFileId::new(f.id),
                media_item_id: MediaItemId::new(item.id),
                media_title: item.title.clone(),
                media_year: item.year,
                media_type,
                tmdb_id: tmdb_by_item.get(&item.id).copied(),
                library_id: LibraryId::new(t.library_id),
                library_name: lib_names
                    .get(&t.library_id)
                    .cloned()
                    .unwrap_or_else(|| format!("Library #{}", t.library_id)),
                version_target_id: VersionTargetId::new(t.id),
                version_label: t.label.clone(),
                relative_path: f.relative_path.clone(),
                size_bytes: f.size_bytes,
                resolution: f.resolution.clone(),
                video_codec: f.video_codec.clone(),
                audio_codec: f.audio_codec.clone(),
            });
        }
        unmatched_files.sort_by(|a, b| {
            a.media_title
                .to_lowercase()
                .cmp(&b.media_title.to_lowercase())
                .then_with(|| a.relative_path.cmp(&b.relative_path))
        });

        let total_count = unmatched_items.len() + unmatched_files.len();
        Ok(UnmatchedSummaryView {
            unmatched_items,
            unmatched_files,
            total_count,
        })
    }

    pub async fn count_unmatched(
        &self,
        library_id: Option<LibraryId>,
    ) -> Result<UnmatchedCountView, CoreError> {
        let conn = self.db.read().conn();
        let backend = conn.get_database_backend();

        // 1. Distinct media_items with at least one version_target (in library_id if specified)
        //    that have no positive TMDB external ID.
        let mut tmdb_exists = Query::select();
        tmdb_exists
            .expr(Expr::val(1))
            .from(media_external_ids::Entity)
            .and_where(
                Expr::col((
                    media_external_ids::Entity,
                    media_external_ids::Column::MediaItemId,
                ))
                .equals((version_targets::Entity, version_targets::Column::MediaItemId)),
            )
            .and_where(
                Expr::col((
                    media_external_ids::Entity,
                    media_external_ids::Column::Provider,
                ))
                .is_in([
                    ExternalIdProvider::TmdbMovie.as_str(),
                    ExternalIdProvider::TmdbTv.as_str(),
                ]),
            )
            .and_where(
                Expr::col((
                    media_external_ids::Entity,
                    media_external_ids::Column::ExternalId,
                ))
                .ne(""),
            )
            .and_where(
                Expr::col((
                    media_external_ids::Entity,
                    media_external_ids::Column::ExternalId,
                ))
                .ne("0"),
            );

        let mut items_stmt = Query::select();
        items_stmt
            .expr_as(
                Expr::col((version_targets::Entity, version_targets::Column::MediaItemId))
                    .count_distinct()
                    .cast_as(Alias::new("BIGINT")),
                Alias::new("cnt"),
            )
            .from(version_targets::Entity)
            .inner_join(
                media_items::Entity,
                Expr::col((media_items::Entity, media_items::Column::Id))
                    .equals((version_targets::Entity, version_targets::Column::MediaItemId)),
            )
            .and_where(Expr::exists(tmdb_exists).not());
        if let Some(lid) = library_id {
            items_stmt.and_where(
                Expr::col((version_targets::Entity, version_targets::Column::LibraryId))
                    .eq(lid.as_i64()),
            );
        }

        let unmatched_items_count = usize::try_from(
            conn.query_one_raw(backend.build(&items_stmt))
                .await?
                .and_then(|row| row.try_get_by_index::<i64>(0).ok())
                .unwrap_or(0),
        )
        .unwrap_or(0);

        // 2. Non-movie media_files not linked to any episode in media_file_episodes.
        let mut ep_exists = Query::select();
        ep_exists
            .expr(Expr::val(1))
            .from(media_file_episodes::Entity)
            .and_where(
                Expr::col((
                    media_file_episodes::Entity,
                    media_file_episodes::Column::MediaFileId,
                ))
                .equals((media_files::Entity, media_files::Column::Id)),
            );

        let mut files_stmt = Query::select();
        files_stmt
            .expr_as(
                Expr::col((media_files::Entity, media_files::Column::Id))
                    .count()
                    .cast_as(Alias::new("BIGINT")),
                Alias::new("cnt"),
            )
            .from(media_files::Entity)
            .inner_join(
                version_targets::Entity,
                Expr::col((version_targets::Entity, version_targets::Column::Id))
                    .equals((media_files::Entity, media_files::Column::VersionTargetId)),
            )
            .inner_join(
                media_items::Entity,
                Expr::col((media_items::Entity, media_items::Column::Id))
                    .equals((version_targets::Entity, version_targets::Column::MediaItemId)),
            )
            .and_where(
                Expr::col((media_items::Entity, media_items::Column::MediaType))
                    .ne(MediaType::Movie.as_str()),
            )
            .and_where(Expr::exists(ep_exists).not());
        if let Some(lid) = library_id {
            files_stmt.and_where(
                Expr::col((version_targets::Entity, version_targets::Column::LibraryId))
                    .eq(lid.as_i64()),
            );
        }

        let unmatched_files_count = usize::try_from(
            conn.query_one_raw(backend.build(&files_stmt))
                .await?
                .and_then(|row| row.try_get_by_index::<i64>(0).ok())
                .unwrap_or(0),
        )
        .unwrap_or(0);

        Ok(UnmatchedCountView {
            unmatched_items_count,
            unmatched_files_count,
            total_count: unmatched_items_count + unmatched_files_count,
        })
    }

    pub async fn assign_file_episodes(
        &self,
        file_id: MediaFileId,
        episode_ids: Vec<EpisodeId>,
    ) -> Result<(), CoreError> {
        if episode_ids.len() > 50 {
            return Err(CoreError::validation(
                "Cannot assign more than 50 episodes to a single file",
                Some("episode_ids"),
            ));
        }

        let unique_ep_ids: Vec<i64> = episode_ids
            .into_iter()
            .map(|e| e.as_i64())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let (media_item_id, target_id) = self
            .db
            .write_tx(|tx| {
                let unique_ep_ids = unique_ep_ids.clone();
                Box::pin(async move {
                    let file = media_files::Entity::find_by_id(file_id.as_i64())
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("Media file {file_id} not found"))
                        })?;
                    let target = version_targets::Entity::find_by_id(file.version_target_id)
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!(
                                "Version target {} not found",
                                file.version_target_id
                            ))
                        })?;

                    if !unique_ep_ids.is_empty() {
                        let eps = episodes::Entity::find()
                            .filter(episodes::Column::Id.is_in(unique_ep_ids.clone()))
                            .filter(episodes::Column::MediaItemId.eq(target.media_item_id))
                            .all(tx)
                            .await?;
                        if eps.len() != unique_ep_ids.len() {
                            return Err(CoreError::validation(
                                "One or more episodes do not belong to this media item",
                                Some("episode_ids"),
                            ));
                        }
                    }

                    media_file_episodes::Entity::delete_many()
                        .filter(media_file_episodes::Column::MediaFileId.eq(file.id))
                        .exec(tx)
                        .await?;

                    for ep_id in unique_ep_ids {
                        media_file_episodes::ActiveModel {
                            media_file_id: Set(file.id),
                            episode_id: Set(ep_id),
                        }
                        .insert(tx)
                        .await?;
                    }

                    let ruleset = load_compiled_ruleset_from_db(tx).await?;
                    let profile = if let Some(pid) = target.quality_profile_id {
                        load_domain_quality_profile_in_tx(tx, QualityProfileId::new(pid)).await?
                    } else {
                        None
                    };
                    recompute_target_rollups(
                        tx,
                        VersionTargetId::new(target.id),
                        profile.as_ref(),
                        Some(&ruleset),
                    )
                    .await?;

                    Ok::<(i64, i64), CoreError>((target.media_item_id, target.id))
                })
            })
            .await?;

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: MediaItemId::new(media_item_id),
            reason: "file_episodes_assigned".to_string(),
        });

        let _ = target_id;
        Ok(())
    }

    pub async fn refresh_metadata_with_tmdb(
        &self,
        id: MediaItemId,
        tmdb: &TmdbClient,
        override_tmdb_id: Option<i32>,
    ) -> Result<MediaItemDetail, CoreError> {
        self.refresh_metadata_with_tmdb_and_quality(id, tmdb, override_tmdb_id, None)
            .await
    }

    pub async fn refresh_metadata_with_tmdb_and_quality(
        &self,
        id: MediaItemId,
        tmdb: &TmdbClient,
        override_tmdb_id: Option<i32>,
        quality: Option<&QualityService>,
    ) -> Result<MediaItemDetail, CoreError> {
        let existing = self.get_item(id).await?;
        let provider = match existing.media_type {
            MediaType::Movie => ExternalIdProvider::TmdbMovie,
            MediaType::Series | MediaType::Anime => ExternalIdProvider::TmdbTv,
        };
        let existing_tmdb_id = existing
            .external_ids
            .iter()
            .find(|e| e.provider == provider)
            .and_then(|e| e.external_id.parse::<i32>().ok())
            .filter(|&n| n > 0);
        let tmdb_id = match override_tmdb_id {
            Some(tid) if tid > 0 => tid,
            Some(_) => {
                return Err(CoreError::validation(
                    "tmdb_id must be positive",
                    Some("tmdb_id"),
                ));
            }
            None => existing_tmdb_id.ok_or_else(|| {
                CoreError::BadRequest(
                    "No TMDB ID is linked to this item yet. Use Fix Match to identify it first."
                        .to_string(),
                )
            })?,
        };
        let is_rematch = override_tmdb_id.is_some() && existing_tmdb_id != Some(tmdb_id);

        let now = Utc::now().fixed_offset();

        if existing.media_type == MediaType::Movie {
            let details = tmdb
                .movie_details(tmdb_id)
                .await
                .map_err(|e| CoreError::External(e.to_string()))?;
            let mut ext_ids = vec![(ExternalIdProvider::TmdbMovie, details.tmdb_id.to_string())];
            if let Some(ref imdb) = details.imdb_id {
                ext_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
            }
            let genres = details.genres.clone();
            let sort_title = make_sort_title(&details.title);

            self.db
                .write_tx(|tx| {
                    let details = details.clone();
                    let ext_ids = ext_ids.clone();
                    let genres = genres.clone();
                    let sort_title = sort_title.clone();
                    Box::pin(async move {
                        let model = media_items::Entity::find_by_id(id.as_i64())
                            .one(tx)
                            .await?
                            .ok_or_else(|| {
                                CoreError::NotFound(format!("Media item {id} not found"))
                            })?;
                        let mut am: media_items::ActiveModel = model.into();
                        am.title = Set(details.title);
                        am.sort_title = Set(sort_title);
                        am.year = Set(details.year);
                        am.overview = Set(details.overview);
                        am.status = Set(details.status);
                        am.poster_url = Set(details.poster_url);
                        am.backdrop_url = Set(details.backdrop_url);
                        am.runtime_mins = Set(details.runtime_mins);
                        am.content_rating = Set(details.content_rating);
                        am.original_language = Set(details.original_language);
                        if is_rematch {
                            am.collection_id = Set(None);
                        }
                        am.last_metadata_sync_at = Set(Some(now));
                        am.updated_at = Set(now);
                        am.update(tx).await?;

                        let md = movie_details::ActiveModel {
                            media_item_id: Set(id.as_i64()),
                            in_cinemas_date: Set(details.in_cinemas_date),
                            digital_release_date: Set(details.digital_release_date),
                            physical_release_date: Set(details.physical_release_date),
                        };
                        movie_details::Entity::insert(md)
                            .on_conflict(
                                OnConflict::column(movie_details::Column::MediaItemId)
                                    .update_columns([
                                        movie_details::Column::InCinemasDate,
                                        movie_details::Column::DigitalReleaseDate,
                                        movie_details::Column::PhysicalReleaseDate,
                                    ])
                                    .to_owned(),
                            )
                            .exec(tx)
                            .await?;

                        if is_rematch {
                            media_external_ids::Entity::delete_many()
                                .filter(media_external_ids::Column::MediaItemId.eq(id.as_i64()))
                                .exec(tx)
                                .await?;
                        }
                        for (prov, ext_val) in ext_ids {
                            if !is_rematch {
                                media_external_ids::Entity::delete_many()
                                    .filter(media_external_ids::Column::MediaItemId.eq(id.as_i64()))
                                    .filter(media_external_ids::Column::Provider.eq(prov.as_str()))
                                    .exec(tx)
                                    .await?;
                            }
                            media_external_ids::ActiveModel {
                                media_item_id: Set(id.as_i64()),
                                provider: Set(prov.as_str().to_string()),
                                external_id: Set(ext_val),
                                ..Default::default()
                            }
                            .insert(tx)
                            .await
                            .map_err(|e| {
                                if is_unique_violation(&e) {
                                    CoreError::Conflict(
                                        "Another media item in your library already uses this TMDB ID"
                                            .into(),
                                    )
                                } else {
                                    CoreError::from(e)
                                }
                            })?;
                        }

                        sync_genres(tx, id.as_i64(), &genres).await?;
                        Ok::<(), CoreError>(())
                    })
                })
                .await?;

            if let Some(col_tmdb_id) = details.collection_tmdb_id
                && let Err(err) = self.sync_collection_from_tmdb(tmdb, col_tmdb_id).await
            {
                tracing::warn!(
                    media_item_id = %id,
                    collection_tmdb_id = col_tmdb_id,
                    error = %err,
                    "failed syncing movie collection during metadata refresh"
                );
            }
        } else {
            let details = tmdb
                .tv_details(tmdb_id)
                .await
                .map_err(|e| CoreError::External(e.to_string()))?;

            // Fetch episodes for each season concurrently (bounded) outside DB transaction.
            const MAX_CONCURRENT_SEASON_FETCHES: usize = 6;
            let semaphore = tokio::sync::Semaphore::new(MAX_CONCURRENT_SEASON_FETCHES);
            let season_results = join_all(details.seasons.iter().map(|s| {
                let sem = &semaphore;
                async move {
                    let _permit = sem
                        .acquire()
                        .await
                        .expect("season fetch semaphore should never be closed");
                    let eps = tmdb
                        .tv_season_episodes(tmdb_id, s.season_number)
                        .await
                        .map_err(|e| {
                            CoreError::External(format!(
                                "TMDB season {} fetch failed: {e}",
                                s.season_number
                            ))
                        })?;
                    Ok::<UpsertSeasonInput, CoreError>(UpsertSeasonInput {
                        season_number: s.season_number,
                        name: s.name.clone(),
                        overview: s.overview.clone(),
                        poster_url: s.poster_url.clone(),
                        air_date: s.air_date.clone(),
                        episodes: eps
                            .into_iter()
                            .map(|e| UpsertEpisodeInput {
                                episode_number: e.episode_number,
                                absolute_number: None,
                                scene_season_number: None,
                                scene_episode_number: None,
                                scene_absolute_number: None,
                                title: e.title,
                                overview: e.overview,
                                air_date: e.air_date,
                                air_timestamp: None,
                                runtime_mins: e.runtime_mins,
                            })
                            .collect(),
                    })
                }
            }))
            .await;

            let mut seasons_input = Vec::with_capacity(season_results.len());
            for res in season_results {
                seasons_input.push(res?);
            }

            let mut ext_ids = vec![(ExternalIdProvider::TmdbTv, details.tmdb_id.to_string())];
            if let Some(tvdb) = details.tvdb_id {
                ext_ids.push((ExternalIdProvider::Tvdb, tvdb.to_string()));
            }
            if let Some(ref imdb) = details.imdb_id {
                ext_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
            }
            let genres = details.genres.clone();
            let sort_title = make_sort_title(&details.title);

            self.db
                .write_tx(|tx| {
                    let details = details.clone();
                    let ext_ids = ext_ids.clone();
                    let genres = genres.clone();
                    let sort_title = sort_title.clone();
                    Box::pin(async move {
                        let model = media_items::Entity::find_by_id(id.as_i64())
                            .one(tx)
                            .await?
                            .ok_or_else(|| {
                                CoreError::NotFound(format!("Media item {id} not found"))
                            })?;
                        let mut am: media_items::ActiveModel = model.into();
                        am.title = Set(details.title);
                        am.sort_title = Set(sort_title);
                        am.year = Set(details.year);
                        am.overview = Set(details.overview);
                        am.status = Set(details.status);
                        am.poster_url = Set(details.poster_url);
                        am.backdrop_url = Set(details.backdrop_url);
                        am.runtime_mins = Set(details.runtime_mins);
                        am.content_rating = Set(details.content_rating);
                        am.original_language = Set(details.original_language);
                        am.last_metadata_sync_at = Set(Some(now));
                        am.updated_at = Set(now);
                        am.update(tx).await?;

                        let cleaned_network = clean_opt_len(details.network_name, 128);
                        if is_rematch || cleaned_network.is_some() {
                            if let Some(existing_sd) =
                                series_details::Entity::find_by_id(id.as_i64())
                                    .one(tx)
                                    .await?
                            {
                                let mut sd_am: series_details::ActiveModel = existing_sd.into();
                                sd_am.network_name = Set(cleaned_network);
                                if is_rematch {
                                    sd_am.broadcast_type = Set(None);
                                    sd_am.tmdb_episode_group_id = Set(None);
                                }
                                sd_am.update(tx).await?;
                            } else if let Some(network) = cleaned_network {
                                let default_series_type = if existing.media_type == MediaType::Anime
                                {
                                    SeriesType::Anime
                                } else {
                                    SeriesType::Standard
                                };
                                series_details::ActiveModel {
                                    media_item_id: Set(id.as_i64()),
                                    series_type: Set(default_series_type.as_str().to_string()),
                                    broadcast_type: Set(None),
                                    network_name: Set(Some(network)),
                                    episode_ordering: Set(EpisodeOrdering::TmdbAired
                                        .as_str()
                                        .to_string()),
                                    tmdb_episode_group_id: Set(None),
                                }
                                .insert(tx)
                                .await?;
                            }
                        }

                        if is_rematch {
                            media_external_ids::Entity::delete_many()
                                .filter(media_external_ids::Column::MediaItemId.eq(id.as_i64()))
                                .exec(tx)
                                .await?;
                        }
                        for (prov, ext_val) in ext_ids {
                            if !is_rematch {
                                media_external_ids::Entity::delete_many()
                                    .filter(media_external_ids::Column::MediaItemId.eq(id.as_i64()))
                                    .filter(media_external_ids::Column::Provider.eq(prov.as_str()))
                                    .exec(tx)
                                    .await?;
                            }
                            media_external_ids::ActiveModel {
                                media_item_id: Set(id.as_i64()),
                                provider: Set(prov.as_str().to_string()),
                                external_id: Set(ext_val),
                                ..Default::default()
                            }
                            .insert(tx)
                            .await
                            .map_err(|e| {
                                if is_unique_violation(&e) {
                                    CoreError::Conflict(
                                        "Another media item in your library already uses this TMDB ID"
                                            .into(),
                                    )
                                } else {
                                    CoreError::from(e)
                                }
                            })?;
                        }

                        if is_rematch {
                            episodes::Entity::delete_many()
                                .filter(episodes::Column::MediaItemId.eq(id.as_i64()))
                                .exec(tx)
                                .await?;
                            seasons::Entity::delete_many()
                                .filter(seasons::Column::MediaItemId.eq(id.as_i64()))
                                .exec(tx)
                                .await?;
                        }

                        sync_genres(tx, id.as_i64(), &genres).await?;
                        Ok::<(), CoreError>(())
                    })
                })
                .await?;

            if !seasons_input.is_empty() || is_rematch {
                self.sync_seasons_and_episodes(id, seasons_input, quality)
                    .await?;
            }
        }

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: id,
            reason: if override_tmdb_id.is_some() {
                "rematched".to_string()
            } else {
                "metadata_refreshed".to_string()
            },
        });

        self.get_item(id).await
    }

    pub async fn replace_fribb_mappings(&self, entries: &[FribbEntry]) -> Result<usize, CoreError> {
        let now = Utc::now().fixed_offset();
        let total = entries.len();
        let max_old_id = anime_id_mappings::Entity::find()
            .filter(anime_id_mappings::Column::Source.eq("fribb"))
            .order_by_desc(anime_id_mappings::Column::Id)
            .one(self.db.read().conn())
            .await?
            .map(|r| r.id);

        for chunk in entries.chunks(FRIBB_INSERT_CHUNK_SIZE) {
            let chunk = chunk.to_vec();
            self.db
                .write_tx(|tx| {
                    Box::pin(async move {
                        let models: Vec<anime_id_mappings::ActiveModel> = chunk
                            .into_iter()
                            .map(|e| anime_id_mappings::ActiveModel {
                                anilist_id: Set(e.anilist_id),
                                anidb_id: Set(e.anidb_id),
                                mal_id: Set(e.mal_id),
                                tmdb_id: Set(e.tmdb_id),
                                tvdb_id: Set(e.tvdb_id),
                                imdb_id: Set(clean_opt_len(e.imdb_id, 32)),
                                media_type: Set(e.media_type.chars().take(32).collect()),
                                season_tmdb: Set(e.season_tmdb),
                                season_tvdb: Set(e.season_tvdb),
                                source: Set("fribb".to_string()),
                                updated_at: Set(now),
                                ..Default::default()
                            })
                            .collect();
                        anime_id_mappings::Entity::insert_many(models)
                            .exec(tx)
                            .await?;
                        Ok::<_, CoreError>(())
                    })
                })
                .await?;
        }

        if let Some(old_max) = max_old_id {
            self.db
                .write_tx(|tx| {
                    Box::pin(async move {
                        anime_id_mappings::Entity::delete_many()
                            .filter(anime_id_mappings::Column::Source.eq("fribb"))
                            .filter(anime_id_mappings::Column::Id.lte(old_max))
                            .exec(tx)
                            .await?;
                        Ok::<_, CoreError>(())
                    })
                })
                .await?;
        }

        Ok(total)
    }

    pub async fn lookup_anime_mappings(
        &self,
        query: AnimeMappingQuery,
    ) -> Result<Vec<AnimeMappingView>, CoreError> {
        let mut cond = Condition::any();
        let mut has_filter = false;
        if let Some(id) = query.anilist_id {
            cond = cond.add(anime_id_mappings::Column::AnilistId.eq(id));
            has_filter = true;
        }
        if let Some(id) = query.anidb_id {
            cond = cond.add(anime_id_mappings::Column::AnidbId.eq(id));
            has_filter = true;
        }
        if let Some(id) = query.mal_id {
            cond = cond.add(anime_id_mappings::Column::MalId.eq(id));
            has_filter = true;
        }
        if let Some(id) = query.tmdb_id {
            cond = cond.add(anime_id_mappings::Column::TmdbId.eq(id));
            has_filter = true;
        }
        if let Some(id) = query.tvdb_id {
            cond = cond.add(anime_id_mappings::Column::TvdbId.eq(id));
            has_filter = true;
        }
        if let Some(imdb) = query
            .imdb_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cond = cond.add(anime_id_mappings::Column::ImdbId.eq(imdb.to_string()));
            has_filter = true;
        }
        if !has_filter {
            return Ok(Vec::new());
        }

        let rows = anime_id_mappings::Entity::find()
            .filter(cond)
            .order_by_asc(anime_id_mappings::Column::Id)
            .all(self.db.read().conn())
            .await?;

        Ok(rows
            .into_iter()
            .map(|r| AnimeMappingView {
                id: AnimeMappingId::new(r.id),
                anilist_id: r.anilist_id,
                anidb_id: r.anidb_id,
                mal_id: r.mal_id,
                tmdb_id: r.tmdb_id,
                tvdb_id: r.tvdb_id,
                imdb_id: r.imdb_id,
                media_type: r.media_type,
                season_tmdb: r.season_tmdb,
                season_tvdb: r.season_tvdb,
                source: r.source,
                updated_at: r.updated_at.with_timezone(&Utc),
            })
            .collect())
    }
}

fn validate_title(raw: &str) -> Result<String, CoreError> {
    let clean = raw.trim().to_string();
    if clean.is_empty() || clean.len() > 255 {
        return Err(CoreError::validation(
            "Media title must be between 1 and 255 characters",
            Some("title"),
        ));
    }
    Ok(clean)
}

fn compute_sort_title(title: &str) -> String {
    let generated = make_sort_title(title);
    let clean = generated.trim();
    if clean.is_empty() {
        title.trim().to_ascii_lowercase().chars().take(255).collect()
    } else {
        clean.chars().take(255).collect()
    }
}

fn clean_opt_len(raw: Option<String>, max_len: usize) -> Option<String> {
    raw.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(max_len).collect())
}

fn escape_like_literal(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        match c {
            '\0' => {}
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

fn normalize_external_ids(
    raw: &[(ExternalIdProvider, String)],
) -> Result<Vec<(ExternalIdProvider, String)>, CoreError> {
    let mut map: BTreeMap<ExternalIdProvider, String> = BTreeMap::new();
    for (provider, val) in raw {
        let clean = val.trim().to_string();
        if clean.is_empty() {
            continue;
        }
        if clean.len() > 64 {
            return Err(CoreError::validation(
                "External ID must not exceed 64 characters",
                Some("external_ids"),
            ));
        }
        map.insert(*provider, clean);
    }
    Ok(map.into_iter().collect())
}

fn normalize_aliases(raw: &[UpsertAliasInput]) -> Vec<(String, String, Option<String>, String)> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in raw {
        let alias = item.alias.trim();
        if alias.is_empty() {
            continue;
        }
        let alias_capped: String = alias.chars().take(255).collect();
        let norm: String = alias_capped.to_lowercase();
        if !seen.insert(norm.clone()) {
            continue;
        }
        let source = item
            .source
            .trim()
            .chars()
            .take(32)
            .collect::<String>();
        let source = if source.is_empty() {
            "metadata".to_string()
        } else {
            source
        };
        out.push((
            alias_capped,
            norm,
            clean_opt_len(item.language.clone(), 32),
            source,
        ));
    }
    out
}

fn normalize_genres(raw: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for g in raw {
        let clean = g.trim();
        if clean.is_empty() {
            continue;
        }
        let capped: String = clean.chars().take(64).collect();
        if seen.insert(capped.to_ascii_lowercase()) {
            out.push(capped);
        }
    }
    out
}

async fn resolve_existing_item_id(
    tx: &DatabaseTransaction,
    expected_type: MediaType,
    ext_ids: &[(ExternalIdProvider, String)],
) -> Result<Option<i64>, CoreError> {
    let mut matched_ids = BTreeSet::new();
    for (provider, val) in ext_ids {
        if let Some(row) = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::Provider.eq(provider.as_str()))
            .filter(media_external_ids::Column::ExternalId.eq(val))
            .one(tx)
            .await?
        {
            matched_ids.insert(row.media_item_id);
        }
    }
    if matched_ids.len() > 1 {
        return Err(CoreError::Conflict(
            "Supplied external IDs resolve to different existing media items".to_string(),
        ));
    }
    if let Some(&item_id) = matched_ids.iter().next() {
        if let Some(existing) = media_items::Entity::find_by_id(item_id).one(tx).await? {
            let existing_is_movie = existing.media_type == MediaType::Movie.as_str();
            let expected_is_movie = expected_type == MediaType::Movie;
            if existing_is_movie != expected_is_movie {
                return Err(CoreError::Conflict(format!(
                    "External ID belongs to a '{}' media item, incompatible with '{}'",
                    existing.media_type,
                    expected_type.as_str()
                )));
            }
        }
        return Ok(Some(item_id));
    }
    Ok(None)
}

async fn sync_external_ids(
    tx: &DatabaseTransaction,
    media_item_id: i64,
    ext_ids: &[(ExternalIdProvider, String)],
) -> Result<(), CoreError> {
    for (provider, val) in ext_ids {
        let existing_for_item = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::MediaItemId.eq(media_item_id))
            .filter(media_external_ids::Column::Provider.eq(provider.as_str()))
            .one(tx)
            .await?;

        if let Some(row) = existing_for_item {
            if row.external_id != *val {
                let mut active: media_external_ids::ActiveModel = row.into();
                active.external_id = Set(val.clone());
                active.update(tx).await.map_err(map_catalog_db_err)?;
            }
        } else {
            media_external_ids::ActiveModel {
                media_item_id: Set(media_item_id),
                provider: Set(provider.as_str().to_string()),
                external_id: Set(val.clone()),
                ..Default::default()
            }
            .insert(tx)
            .await
            .map_err(map_catalog_db_err)?;
        }
    }
    Ok(())
}

async fn replace_aliases(
    tx: &DatabaseTransaction,
    media_item_id: i64,
    aliases: &[(String, String, Option<String>, String)],
) -> Result<(), CoreError> {
    let existing = media_aliases::Entity::find()
        .filter(media_aliases::Column::MediaItemId.eq(media_item_id))
        .all(tx)
        .await?;
    let desired_norms: BTreeSet<&str> = aliases.iter().map(|(_, norm, _, _)| norm.as_str()).collect();
    let mut existing_norms: BTreeSet<String> = BTreeSet::new();
    for row in existing {
        if !desired_norms.contains(row.normalized_alias.as_str()) {
            media_aliases::Entity::delete_by_id(row.id).exec(tx).await?;
        } else {
            existing_norms.insert(row.normalized_alias);
        }
    }
    for (alias, norm, lang, source) in aliases {
        if existing_norms.contains(norm) {
            continue;
        }
        existing_norms.insert(norm.clone());
        media_aliases::ActiveModel {
            media_item_id: Set(media_item_id),
            alias: Set(alias.clone()),
            normalized_alias: Set(norm.clone()),
            language: Set(lang.clone()),
            source: Set(source.clone()),
            ..Default::default()
        }
        .insert(tx)
        .await?;
    }
    Ok(())
}

async fn sync_aliases(
    tx: &DatabaseTransaction,
    media_item_id: i64,
    aliases: &[(String, String, Option<String>, String)],
) -> Result<(), CoreError> {
    if aliases.is_empty() {
        return Ok(());
    }
    let existing_norms: BTreeSet<String> = media_aliases::Entity::find()
        .filter(media_aliases::Column::MediaItemId.eq(media_item_id))
        .all(tx)
        .await?
        .into_iter()
        .map(|a| a.normalized_alias)
        .collect();
    for (alias, norm, lang, source) in aliases {
        if existing_norms.contains(norm) {
            continue;
        }
        media_aliases::ActiveModel {
            media_item_id: Set(media_item_id),
            alias: Set(alias.clone()),
            normalized_alias: Set(norm.clone()),
            language: Set(lang.clone()),
            source: Set(source.clone()),
            ..Default::default()
        }
        .insert(tx)
        .await?;
    }
    Ok(())
}

async fn sync_genres(
    tx: &DatabaseTransaction,
    media_item_id: i64,
    genre_names: &[String],
) -> Result<(), CoreError> {
    media_item_genres::Entity::delete_many()
        .filter(media_item_genres::Column::MediaItemId.eq(media_item_id))
        .exec(tx)
        .await?;
    if genre_names.is_empty() {
        return Ok(());
    }
    for name in genre_names {
        match genres::Entity::insert(genres::ActiveModel {
            name: Set(name.clone()),
            ..Default::default()
        })
        .on_conflict(OnConflict::column(genres::Column::Name).do_nothing().to_owned())
        .exec(tx)
        .await
        {
            Ok(_) | Err(sea_orm::DbErr::RecordNotInserted) => {}
            Err(e) => return Err(e.into()),
        }
    }
    let genre_rows = genres::Entity::find()
        .filter(genres::Column::Name.is_in(genre_names.to_vec()))
        .all(tx)
        .await?;
    for gr in genre_rows {
        media_item_genres::ActiveModel {
            media_item_id: Set(media_item_id),
            genre_id: Set(gr.id),
        }
        .insert(tx)
        .await?;
    }
    Ok(())
}

fn map_catalog_db_err(err: sea_orm::DbErr) -> CoreError {
    if is_unique_violation(&err) {
        CoreError::Conflict("Duplicate external ID or unique catalog constraint violated".to_string())
    } else if is_foreign_key_violation(&err) {
        CoreError::validation(
            "Referenced collection or foreign key does not exist",
            None::<&str>,
        )
    } else {
        CoreError::from(err)
    }
}

fn model_to_item_summary(row: media_items::Model) -> MediaItemSummary {
    let media_type = row.media_type.parse::<MediaType>().unwrap_or(MediaType::Movie);
    MediaItemSummary {
        id: MediaItemId::new(row.id),
        media_type,
        title: row.title,
        sort_title: row.sort_title,
        year: row.year,
        status: row.status,
        poster_url: row.poster_url,
        backdrop_url: row.backdrop_url,
        collection_id: row.collection_id.map(CollectionId::new),
        created_at: row.created_at.with_timezone(&Utc),
        updated_at: row.updated_at.with_timezone(&Utc),
    }
}

async fn hydrate_media_item_detail(
    conn: &DatabaseConnection,
    row: media_items::Model,
) -> Result<MediaItemDetail, CoreError> {
    let media_type = row.media_type.parse::<MediaType>().unwrap_or(MediaType::Movie);
    let movie_details_row = if media_type == MediaType::Movie {
        movie_details::Entity::find_by_id(row.id).one(conn).await?
    } else {
        None
    };
    let series_details_row = if media_type != MediaType::Movie {
        series_details::Entity::find_by_id(row.id).one(conn).await?
    } else {
        None
    };

    let ext_rows = media_external_ids::Entity::find()
        .filter(media_external_ids::Column::MediaItemId.eq(row.id))
        .order_by_asc(media_external_ids::Column::Provider)
        .all(conn)
        .await?;
    let external_ids = ext_rows
        .into_iter()
        .filter_map(|e| {
            e.provider
                .parse::<ExternalIdProvider>()
                .ok()
                .map(|provider| ExternalIdView {
                    provider,
                    external_id: e.external_id,
                })
        })
        .collect();

    let alias_rows = media_aliases::Entity::find()
        .filter(media_aliases::Column::MediaItemId.eq(row.id))
        .order_by_asc(media_aliases::Column::Id)
        .all(conn)
        .await?;
    let aliases = alias_rows
        .into_iter()
        .map(|a| MediaAliasView {
            alias: a.alias,
            language: a.language,
            source: a.source,
        })
        .collect();

    let genre_joins = media_item_genres::Entity::find()
        .filter(media_item_genres::Column::MediaItemId.eq(row.id))
        .all(conn)
        .await?;
    let genre_ids: Vec<i64> = genre_joins.into_iter().map(|j| j.genre_id).collect();
    let genre_list = if genre_ids.is_empty() {
        Vec::new()
    } else {
        genres::Entity::find()
            .filter(genres::Column::Id.is_in(genre_ids))
            .order_by_asc(genres::Column::Name)
            .all(conn)
            .await?
            .into_iter()
            .map(|g| GenreView {
                id: GenreId::new(g.id),
                name: g.name,
            })
            .collect()
    };

    let season_rows = seasons::Entity::find()
        .filter(seasons::Column::MediaItemId.eq(row.id))
        .order_by_asc(seasons::Column::SeasonNumber)
        .all(conn)
        .await?;
    let episode_rows = episodes::Entity::find()
        .filter(episodes::Column::MediaItemId.eq(row.id))
        .order_by_asc(episodes::Column::SeasonNumber)
        .order_by_asc(episodes::Column::EpisodeNumber)
        .all(conn)
        .await?;

    let mut eps_by_season: HashMap<i64, Vec<EpisodeView>> = HashMap::new();
    for ep in episode_rows {
        eps_by_season
            .entry(ep.season_id)
            .or_default()
            .push(EpisodeView {
                id: EpisodeId::new(ep.id),
                season_id: SeasonId::new(ep.season_id),
                season_number: ep.season_number,
                episode_number: ep.episode_number,
                absolute_number: ep.absolute_number,
                scene_season_number: ep.scene_season_number,
                scene_episode_number: ep.scene_episode_number,
                scene_absolute_number: ep.scene_absolute_number,
                title: ep.title,
                overview: ep.overview,
                air_date: ep.air_date,
                air_timestamp: ep.air_timestamp.map(|ts| ts.with_timezone(&Utc)),
                runtime_mins: ep.runtime_mins,
            });
    }

    let seasons = season_rows
        .into_iter()
        .map(|s| {
            let episodes = eps_by_season.remove(&s.id).unwrap_or_default();
            SeasonWithEpisodesView {
                id: SeasonId::new(s.id),
                season_number: s.season_number,
                name: s.name,
                overview: s.overview,
                poster_url: s.poster_url,
                air_date: s.air_date,
                episodes,
            }
        })
        .collect();

    let collection_name = if let Some(cid) = row.collection_id {
        collections::Entity::find_by_id(cid)
            .one(conn)
            .await?
            .map(|c| c.title)
    } else {
        None
    };

    Ok(MediaItemDetail {
        id: MediaItemId::new(row.id),
        media_type,
        title: row.title,
        sort_title: row.sort_title,
        year: row.year,
        overview: row.overview,
        status: row.status,
        poster_url: row.poster_url,
        backdrop_url: row.backdrop_url,
        runtime_mins: row.runtime_mins,
        content_rating: row.content_rating,
        original_language: row.original_language,
        collection_id: row.collection_id.map(CollectionId::new),
        collection_name,
        last_metadata_sync_at: row.last_metadata_sync_at.map(|ts| ts.with_timezone(&Utc)),
        movie_details: movie_details_row.map(|md| MovieDetailsView {
            in_cinemas_date: md.in_cinemas_date,
            digital_release_date: md.digital_release_date,
            physical_release_date: md.physical_release_date,
        }),
        series_details: series_details_row.map(|sd| SeriesDetailsView {
            series_type: sd.series_type.parse::<SeriesType>().unwrap_or(SeriesType::Standard),
            broadcast_type: sd.broadcast_type,
            network_name: sd.network_name,
            episode_ordering: sd
                .episode_ordering
                .parse::<EpisodeOrdering>()
                .unwrap_or(EpisodeOrdering::TmdbAired),
            tmdb_episode_group_id: sd.tmdb_episode_group_id,
        }),
        external_ids,
        aliases,
        genres: genre_list,
        seasons,
        created_at: row.created_at.with_timezone(&Utc),
        updated_at: row.updated_at.with_timezone(&Utc),
    })
}

async fn load_enriched_collection_parts_map(
    conn: &DatabaseConnection,
    cols: &[collections::Model],
) -> Result<HashMap<i64, Vec<CollectionPartView>>, CoreError> {
    if cols.is_empty() {
        return Ok(HashMap::new());
    }
    let ids: Vec<i64> = cols.iter().map(|c| c.id).collect();
    let rows = collection_parts::Entity::find()
        .filter(collection_parts::Column::CollectionId.is_in(ids))
        .order_by_asc(collection_parts::Column::ReleaseDate)
        .order_by_asc(collection_parts::Column::TmdbMovieId)
        .all(conn)
        .await?;

    let media_item_ids: Vec<i64> = rows
        .iter()
        .filter_map(|r| r.media_item_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut items_with_files: BTreeSet<i64> = BTreeSet::new();
    for chunk in media_item_ids.chunks(CATALOG_BATCH_CHUNK_SIZE) {
        let owned: Vec<i64> = version_targets::Entity::find()
            .select_only()
            .column(version_targets::Column::MediaItemId)
            .filter(version_targets::Column::MediaItemId.is_in(chunk.to_vec()))
            .filter(version_targets::Column::FileCount.gt(0))
            .into_tuple()
            .all(conn)
            .await?;
        items_with_files.extend(owned);
    }

    let tmdb_ids: Vec<i32> = rows
        .iter()
        .map(|r| r.tmdb_movie_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut excluded_tmdb_ids: BTreeSet<i32> = BTreeSet::new();
    for chunk in tmdb_ids.chunks(CATALOG_BATCH_CHUNK_SIZE) {
        let ex: Vec<i32> = import_exclusions::Entity::find()
            .select_only()
            .column(import_exclusions::Column::TmdbId)
            .filter(import_exclusions::Column::MediaType.eq(MediaType::Movie.as_str()))
            .filter(import_exclusions::Column::TmdbId.is_in(chunk.to_vec()))
            .into_tuple()
            .all(conn)
            .await?;
        excluded_tmdb_ids.extend(ex);
    }

    let mut map: HashMap<i64, Vec<CollectionPartView>> = HashMap::new();
    for r in rows {
        let has_file = r
            .media_item_id
            .is_some_and(|mid| items_with_files.contains(&mid));
        let excluded = excluded_tmdb_ids.contains(&r.tmdb_movie_id);
        map.entry(r.collection_id)
            .or_default()
            .push(CollectionPartView {
                tmdb_movie_id: r.tmdb_movie_id,
                title: r.title,
                year: r.year,
                poster_url: r.poster_url,
                release_date: r.release_date,
                media_item_id: r.media_item_id.map(MediaItemId::new),
                has_file,
                excluded,
            });
    }
    Ok(map)
}

fn build_collection_summary(
    row: collections::Model,
    parts: Vec<CollectionPartView>,
) -> CollectionSummary {
    let part_count = parts.len();
    let available_count = parts.iter().filter(|p| p.media_item_id.is_some()).count();
    let owned_count = parts.iter().filter(|p| p.has_file).count();
    let missing_count = parts
        .iter()
        .filter(|p| p.media_item_id.is_none() && !p.excluded)
        .count();
    CollectionSummary {
        id: CollectionId::new(row.id),
        tmdb_id: row.tmdb_id,
        title: row.title,
        overview: row.overview,
        poster_url: row.poster_url,
        backdrop_url: row.backdrop_url,
        monitored: row.monitored,
        library_id: row.library_id.map(LibraryId::new),
        root_folder_id: row.root_folder_id.map(RootFolderId::new),
        quality_profile_id: row.quality_profile_id.map(QualityProfileId::new),
        minimum_availability: row
            .minimum_availability
            .parse::<MinimumAvailability>()
            .unwrap_or(MinimumAvailability::Released),
        search_on_add: row.search_on_add,
        part_count,
        available_count,
        owned_count,
        missing_count,
        parts,
        last_synced_at: row.last_synced_at.map(|ts| ts.with_timezone(&Utc)),
        created_at: row.created_at.with_timezone(&Utc),
        updated_at: row.updated_at.with_timezone(&Utc),
    }
}

/// Scheduled job handler for `metadata_refresh` (refreshes TMDB metadata for indexed items).
pub struct MetadataRefreshJobHandler;

#[async_trait]
impl JobHandler for MetadataRefreshJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        let Ok(tmdb) = ctx.runtime.settings.tmdb_client().await else {
            return Ok(Some(json!({
                "skipped": true,
                "message": "Metadata refresh skipped (TMDB API key not configured)",
            })));
        };

        let limit = ctx
            .payload
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(200)
            .clamp(1, 5000);

        let item_ids: Vec<(MediaItemId, String)> = {
            let conn = ctx.runtime.db.read().conn();
            let ext_ids = media_external_ids::Entity::find()
                .filter(
                    media_external_ids::Column::Provider.is_in([
                        ExternalIdProvider::TmdbMovie.as_str(),
                        ExternalIdProvider::TmdbTv.as_str(),
                    ]),
                )
                .all(conn)
                .await?;
            let matched_set: BTreeSet<i64> = ext_ids.into_iter().map(|e| e.media_item_id).collect();
            if matched_set.is_empty() {
                Vec::new()
            } else {
                let rows = media_items::Entity::find()
                    .filter(media_items::Column::Id.is_in(matched_set))
                    .order_by_asc(media_items::Column::UpdatedAt)
                    .limit(limit)
                    .all(conn)
                    .await?;
                rows.into_iter()
                    .map(|r| (MediaItemId::new(r.id), r.title))
                    .collect()
            }
        };

        if item_ids.is_empty() {
            return Ok(Some(json!({
                "refreshed": 0,
                "message": "No TMDB-matched items to refresh",
            })));
        }

        let total = i32::try_from(item_ids.len()).unwrap_or(i32::MAX);
        let mut refreshed = 0usize;
        let mut failed = 0usize;

        for (idx, (item_id, title)) in item_ids.into_iter().enumerate() {
            if ctx.cancel.is_cancelled() {
                anyhow::bail!("Metadata refresh cancelled");
            }
            let cur = i32::try_from(idx).unwrap_or(i32::MAX);
            let _ = ctx
                .report_progress(cur, total, Some(format!("Refreshing metadata: {title}")))
                .await;
            match ctx
                .runtime
                .catalog
                .refresh_metadata_with_tmdb(item_id, &tmdb, None)
                .await
            {
                Ok(_) => refreshed += 1,
                Err(err) => {
                    failed += 1;
                    tracing::warn!(
                        media_item_id = %item_id,
                        title = %title,
                        error = %err,
                        "metadata refresh failed for item"
                    );
                }
            }
        }

        let _ = ctx
            .report_progress(
                total,
                total,
                Some(format!(
                    "Metadata refresh finished ({refreshed} refreshed, {failed} failed)"
                )),
            )
            .await;

        tracing::info!(refreshed, failed, "completed scheduled metadata refresh");
        Ok(Some(json!({
            "refreshed": refreshed,
            "failed": failed,
            "message": format!("Refreshed metadata for {refreshed} item(s)"),
        })))
    }
}

/// Scheduled & on-demand job handler for `collection_sync` (discovers collections from
/// TMDB-matched movies and refreshes all TMDB movie collections & parts).
pub struct CollectionSyncJobHandler;

#[async_trait]
impl JobHandler for CollectionSyncJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        let Ok(tmdb) = ctx.runtime.settings.tmdb_client().await else {
            return Ok(Some(json!({
                "skipped": true,
                "message": "Collection sync skipped (TMDB API key not configured)",
            })));
        };

        let existing_collections = ctx
            .runtime
            .catalog
            .list_collections(PageRequest {
                page: Some(1),
                page_size: Some(500),
            })
            .await?
            .items;
        let existing_tmdb_ids: BTreeSet<i32> =
            existing_collections.iter().map(|c| c.tmdb_id).collect();
        let mut tmdb_ids_to_sync = existing_tmdb_ids.clone();

        // Phase 1: Discover collections from existing TMDB-matched movies not yet linked.
        let unlinked_movie_tmdb_ids = ctx
            .runtime
            .catalog
            .list_unlinked_movie_tmdb_ids()
            .await?;
        let discover_total = i32::try_from(unlinked_movie_tmdb_ids.len()).unwrap_or(i32::MAX);
        let mut discovered = 0usize;

        for (idx, movie_tmdb_id) in unlinked_movie_tmdb_ids.into_iter().enumerate() {
            if ctx.cancel.is_cancelled() {
                anyhow::bail!("Collection sync cancelled");
            }
            if idx % 5 == 0 {
                let cur = i32::try_from(idx).unwrap_or(i32::MAX);
                let _ = ctx
                    .report_progress(
                        cur,
                        std::cmp::max(discover_total, 1),
                        Some(format!(
                            "Checking movies for TMDB collections ({idx}/{discover_total})"
                        )),
                    )
                    .await;
            }
            match tmdb.movie_details(movie_tmdb_id).await {
                Ok(details) => {
                    if let Some(col_tmdb_id) = details.collection_tmdb_id
                        && tmdb_ids_to_sync.insert(col_tmdb_id)
                        && !existing_tmdb_ids.contains(&col_tmdb_id)
                    {
                        discovered += 1;
                    }
                }
                Err(err) => {
                    tracing::debug!(
                        movie_tmdb_id,
                        error = %err,
                        "skipping movie during collection discovery"
                    );
                }
            }
        }

        if tmdb_ids_to_sync.is_empty() {
            return Ok(Some(json!({
                "discovered": 0,
                "synced": 0,
                "failed": 0,
                "message": "No collections found for your movies",
            })));
        }

        // Phase 2: Sync each discovered & existing collection from TMDB.
        let total = i32::try_from(tmdb_ids_to_sync.len()).unwrap_or(i32::MAX);
        let mut synced = 0usize;
        let mut failed = 0usize;

        for (idx, col_tmdb_id) in tmdb_ids_to_sync.into_iter().enumerate() {
            if ctx.cancel.is_cancelled() {
                anyhow::bail!("Collection sync cancelled");
            }
            let cur = i32::try_from(idx).unwrap_or(i32::MAX);
            let _ = ctx
                .report_progress(
                    cur,
                    total,
                    Some(format!(
                        "Syncing collection {}/{total} (TMDB #{col_tmdb_id})",
                        idx + 1
                    )),
                )
                .await;

            match ctx
                .runtime
                .catalog
                .sync_collection_from_tmdb(&tmdb, col_tmdb_id)
                .await
            {
                Ok(_) => synced += 1,
                Err(err) => {
                    failed += 1;
                    tracing::warn!(
                        tmdb_id = col_tmdb_id,
                        error = %err,
                        "failed syncing collection from TMDB"
                    );
                }
            }
        }

        let _ = ctx
            .report_progress(
                total,
                total,
                Some(format!(
                    "Collection sync finished ({synced} synced, {discovered} newly discovered, {failed} failed)"
                )),
            )
            .await;

        tracing::info!(
            discovered,
            synced,
            failed,
            "completed collection sync"
        );
        Ok(Some(json!({
            "discovered": discovered,
            "synced": synced,
            "failed": failed,
            "message": format!("Synced {synced} collection(s) ({discovered} newly discovered)"),
        })))
    }
}
