//! Strictly read-only (`ReadDb`) query and aggregation projections for dashboards,
//! library browse, wanted lists, calendar feeds, people credits, discover, and lookup.
//!
//! Does *not* perform database writes (virtual library CRUD lives in
//! [`crate::libraries::LibraryService`]).

use std::collections::HashMap;
use std::time::Duration;

use marquee_db::DbPools;
use marquee_db::entities::{episodes, media_items, movie_details, version_target_episodes};
use marquee_integrations::metadata::{
    TmdbDiscoverEntry, TmdbPersonDetails, TmdbPersonSearchResult,
};
use moka::future::Cache;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

use crate::error::CoreError;
use crate::settings::SettingsService;

mod browse;
mod calendar;
mod dashboard;
mod discover;
mod lookup;
mod people;
mod types;
mod wanted;

pub(super) const IN_CHUNK_SIZE: usize = 500;
pub(super) const MAX_PAGE_NUMBER: u64 = 10_000;

pub use types::{
    BrowseFacets, BrowseSortField, BrowseTargetCard, CalendarEntryView, DashboardRecentActivity,
    DashboardSummary, DiscoverCreditView, DiscoverDetailView, DiscoverEntryView,
    DiscoverSeasonSummaryView, DiscoverShelfCatalogEntry, FacetBucket, LibraryBrowseQuery,
    LibraryBrowseResponse,
    LocalPersonSummaryView, LookupResultView, PersonCreditItemView, PersonDetailView,
    PersonSearchResultView, SaveVirtualLibraryInput, ScrubberBucket, SortDirection,
    TvLookupEnrichment, VirtualLibraryRules, VirtualLibraryView, WantedFilter, WantedItemView,
    WantedPageResponse,
};

#[derive(Clone)]
pub struct ReadModelService {
    pub(super) db: DbPools,
    pub(super) settings: SettingsService,
    pub(super) discover_cache: Cache<String, Vec<TmdbDiscoverEntry>>,
    pub(super) discover_detail_cache: Cache<String, DiscoverDetailView>,
    pub(super) person_search_cache: Cache<String, Vec<TmdbPersonSearchResult>>,
    pub(super) person_detail_cache: Cache<String, TmdbPersonDetails>,
}

impl ReadModelService {
    pub fn new(db: DbPools, settings: SettingsService) -> Self {
        let discover_cache = Cache::builder()
            .max_capacity(256)
            .time_to_live(Duration::from_secs(1800))
            .build();
        let discover_detail_cache = Cache::builder()
            .max_capacity(256)
            .time_to_live(Duration::from_secs(1800))
            .build();
        let person_search_cache = Cache::builder()
            .max_capacity(256)
            .time_to_live(Duration::from_secs(1800))
            .build();
        let person_detail_cache = Cache::builder()
            .max_capacity(256)
            .time_to_live(Duration::from_secs(3600))
            .build();
        Self {
            db,
            settings,
            discover_cache,
            discover_detail_cache,
            person_search_cache,
            person_detail_cache,
        }
    }
}

pub(super) async fn fetch_media_items_by_ids(
    conn: &sea_orm::DatabaseConnection,
    ids: &[i64],
) -> Result<HashMap<i64, media_items::Model>, CoreError> {
    let mut map = HashMap::with_capacity(ids.len());
    for chunk in ids.chunks(IN_CHUNK_SIZE) {
        let rows = media_items::Entity::find()
            .filter(media_items::Column::Id.is_in(chunk.to_vec()))
            .all(conn)
            .await?;
        for m in rows {
            map.insert(m.id, m);
        }
    }
    Ok(map)
}

pub(super) async fn fetch_episodes_by_ids(
    conn: &sea_orm::DatabaseConnection,
    ids: &[i64],
) -> Result<HashMap<i64, episodes::Model>, CoreError> {
    let mut map = HashMap::with_capacity(ids.len());
    for chunk in ids.chunks(IN_CHUNK_SIZE) {
        let rows = episodes::Entity::find()
            .filter(episodes::Column::Id.is_in(chunk.to_vec()))
            .all(conn)
            .await?;
        for e in rows {
            map.insert(e.id, e);
        }
    }
    Ok(map)
}

pub(super) async fn fetch_movie_details_by_item_ids(
    conn: &sea_orm::DatabaseConnection,
    ids: &[i64],
) -> Result<HashMap<i64, movie_details::Model>, CoreError> {
    let mut map = HashMap::with_capacity(ids.len());
    for chunk in ids.chunks(IN_CHUNK_SIZE) {
        let rows = movie_details::Entity::find()
            .filter(movie_details::Column::MediaItemId.is_in(chunk.to_vec()))
            .all(conn)
            .await?;
        for m in rows {
            map.insert(m.media_item_id, m);
        }
    }
    Ok(map)
}

pub(super) async fn fetch_vte_by_targets(
    conn: &sea_orm::DatabaseConnection,
    target_ids: &[i64],
    has_file: bool,
    cutoff_met: Option<bool>,
) -> Result<Vec<version_target_episodes::Model>, CoreError> {
    let mut out = Vec::new();
    for chunk in target_ids.chunks(IN_CHUNK_SIZE) {
        let mut q = version_target_episodes::Entity::find()
            .filter(version_target_episodes::Column::VersionTargetId.is_in(chunk.to_vec()))
            .filter(version_target_episodes::Column::Monitored.eq(true))
            .filter(version_target_episodes::Column::HasFile.eq(has_file));
        if let Some(cm) = cutoff_met {
            q = q.filter(version_target_episodes::Column::CutoffMet.eq(cm));
        }
        let mut batch = q.all(conn).await?;
        out.append(&mut batch);
    }
    Ok(out)
}
