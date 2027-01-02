//! Strictly read-only (`ReadDb`) query and aggregation projections for dashboards,
//! library browse, wanted lists, calendar feeds, people credits, discover, and lookup.
//!
//! Owns `ReadModelService`, instance-owned Moka metadata caches, and shared query helpers.
//! Does *not* perform database writes (virtual library CRUD lives in
//! [`crate::libraries::LibraryService`]).
//! Invariants: all queries target `DbPools::read()`; zero `OnceLock` global mutable caches.

use std::collections::HashMap;
use std::time::Duration;

use marquee_db::DbPools;
use marquee_db::entities::media_items;
use marquee_integrations::metadata::{
    TmdbDiscoverEntry, TmdbPersonDetails, TmdbPersonSearchResult,
};
use moka::future::Cache;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use sha2::{Digest, Sha256};

use crate::error::CoreError;
use crate::settings::SettingsService;

mod analytics;
mod browse;
mod calendar;
mod dashboard;
mod discover;
mod lookup;
mod matchmaker;
mod mobile;
mod people;
mod rewind;
mod taste;
mod types;
mod wanted;

pub(super) const IN_CHUNK_SIZE: usize = 500;
pub(super) const MAX_PAGE_NUMBER: u64 = 10_000;

pub use analytics::{
    AnalyticsBucket, AnalyticsOutlierRow, LibraryAnalyticsView, LibraryStorageSummary,
};
pub use matchmaker::{
    MatchmakerHouseholdUser, MatchmakerOverlapItem, MatchmakerOverlapQuery,
    MatchmakerOverlapResponseView, user_shares_watch_profile,
};
pub use mobile::{
    MobileAdminSummaryView, MobileHomeView, MobileInFlightRequestView, MobileLeavingSoonView,
    MobileResolvedUrlView,
};
pub use rewind::{
    PersonalRewindView, RewindBingeHighlight, RewindCrowdPleaser, RewindFormatBucket,
    RewindGenreBucket, RewindPersonHighlight, RewindTastemakerView, RewindTitleHighlight,
};
pub use taste::{PersonalTasteResponseView, PersonalTasteShelfView, TasteShelfKind};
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
    pub(super) recommendations_cache: Cache<String, Vec<TmdbDiscoverEntry>>,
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
        let recommendations_cache = Cache::builder()
            .max_capacity(256)
            .time_to_live(Duration::from_secs(6 * 3600))
            .build();
        Self {
            db,
            settings,
            discover_cache,
            discover_detail_cache,
            person_search_cache,
            person_detail_cache,
            recommendations_cache,
        }
    }
}

pub(super) fn tmdb_cache_key_prefix(mode: &str, base_url: Option<&str>) -> String {
    let url_hash = match base_url.map(str::trim).filter(|s| !s.is_empty()) {
        Some(u) => {
            let mut hasher = Sha256::new();
            hasher.update(u.as_bytes());
            let digest = hasher.finalize();
            let mut hex = String::with_capacity(12);
            for b in &digest[..6] {
                use std::fmt::Write;
                let _ = write!(&mut hex, "{b:02x}");
            }
            hex
        }
        None => "default".to_string(),
    };
    format!("{mode}:{url_hash}")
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
