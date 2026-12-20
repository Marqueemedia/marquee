use marquee_db::DbPools;

use crate::events::EventBus;

mod anime_mappings;
mod collections;
mod episodes;
mod jobs;
mod mdblist_ratings;
mod media_items;
mod media_queries;
mod merge;
mod refresh;
mod types;
mod unmatched;
mod validation;

pub const JOB_METADATA_REFRESH: &str = "metadata_refresh";
pub const JOB_COLLECTION_SYNC: &str = "collection_sync";

pub(super) const FRIBB_INSERT_CHUNK_SIZE: usize = 1000;
pub(super) const CATALOG_BATCH_CHUNK_SIZE: usize = 500;

pub use jobs::{CollectionSyncJobHandler, MetadataRefreshJobHandler};
pub use mdblist_ratings::{JOB_MDBLIST_RATINGS_SYNC, MdbListRatingsSyncJobHandler};
pub(crate) use refresh::detect_daily_series;
pub(crate) use types::evaluate_monitor_preset;
pub use types::{
    AnimeMappingQuery, AnimeMappingView, CollectionDetail, CollectionPartView, CollectionSummary,
    EpisodeDetailView, EpisodeListFilter, EpisodeSyncSummary, EpisodeView, ExternalIdView,
    GenreView, MediaAliasView, MediaCatalogFilter, MediaCreditView, MediaItemDetail,
    MediaItemSummary, MediaRatingView, MovieDetailsView, SeasonWithEpisodesView, SeriesDetailsView,
    UnmatchedCountView, UnmatchedFileView, UnmatchedItemView, UnmatchedSummaryView,
    UpdateCollectionInput, UpdateMediaItemInput, UpsertAliasInput, UpsertCollectionInput,
    UpsertCollectionPartInput, UpsertEpisodeInput, UpsertMovieInput, UpsertSeasonInput,
    UpsertSeriesInput,
};

#[derive(Clone)]
pub struct CatalogService {
    pub(super) db: DbPools,
    pub(super) events: EventBus,
}

impl CatalogService {
    pub fn new(db: DbPools, events: EventBus) -> Self {
        Self { db, events }
    }
}
