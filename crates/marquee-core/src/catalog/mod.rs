//! Core media catalog service (`CatalogService`) for movies, series, anime, and collections.
//!
//! Owns `CatalogService`, batch chunking constants, job names, and submodule wiring for media
//! CRUD/queries, episodes, collections, anime mappings, ratings sync, merge, refresh, and unmatched items.
//! Does *not* own version targets (`targets/`), file imports (`importer/`), or sidecars (`requests/`).
//! Invariant: stays strictly one-way from Core to sidecars via `TargetLifecycleHook`.

use std::sync::Arc;

use marquee_db::DbPools;

use crate::artwork::ArtworkService;
use crate::events::EventBus;
use crate::hooks::TargetLifecycleHook;
use crate::jobs::JobEngine;
use crate::targets::TargetLockRegistry;

mod anime_mappings;
mod collections;
mod episodes;
mod jobs;
mod media_items;
mod media_queries;
mod merge;
mod refresh;
mod sync_jobs;
mod types;
mod unmatched;
mod validation;

pub const JOB_METADATA_REFRESH: &str = "metadata_refresh";
pub const JOB_COLLECTION_SYNC: &str = "collection_sync";

pub(super) const FRIBB_INSERT_CHUNK_SIZE: usize = 80;
pub(super) const CATALOG_BATCH_CHUNK_SIZE: usize = 500;

pub use jobs::{CollectionSyncJobHandler, MetadataRefreshJobHandler};
pub use sync_jobs::{
    AnimeMappingSyncJobHandler, ImdbRatingsSyncJobHandler, JOB_ANIME_MAPPING_SYNC,
    JOB_IMDB_RATINGS_SYNC,
};
pub(crate) use media_queries::load_known_catalog_posters;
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
    pub(super) jobs: Option<JobEngine>,
    pub(super) artwork: Option<ArtworkService>,
    pub(super) target_locks: Option<Arc<TargetLockRegistry>>,
    pub(super) target_hooks: Vec<Arc<dyn TargetLifecycleHook>>,
}

impl CatalogService {
    pub fn new(db: DbPools, events: EventBus) -> Self {
        Self {
            db,
            events,
            jobs: None,
            artwork: None,
            target_locks: None,
            target_hooks: Vec::new(),
        }
    }

    pub fn with_jobs(mut self, jobs: JobEngine) -> Self {
        self.jobs = Some(jobs);
        self
    }

    pub fn with_artwork(mut self, artwork: ArtworkService) -> Self {
        self.artwork = Some(artwork);
        self
    }

    pub fn with_target_locks(mut self, target_locks: Arc<TargetLockRegistry>) -> Self {
        self.target_locks = Some(target_locks);
        self
    }

    pub(super) fn notify_artwork_pending(&self) {
        if let Some(ref art) = self.artwork {
            art.notify_pending();
        }
    }

    pub fn with_target_hook(mut self, hook: Arc<dyn TargetLifecycleHook>) -> Self {
        self.target_hooks.push(hook);
        self
    }
}
