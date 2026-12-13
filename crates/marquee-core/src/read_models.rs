use std::collections::{BTreeMap, HashMap, HashSet};
use std::str::FromStr;

use chrono::{DateTime, Duration, NaiveDate, Utc};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, FromQueryResult, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, Set, Statement,
    sea_query::{
        Alias, Expr, Func, LikeExpr, NullOrdering, OnConflict, Order, Query, SelectStatement,
        SimpleExpr,
    },
};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};

use marquee_db::{
    DbPools,
    entities::{
        activity_history, episodes, genres, http_metadata_cache, libraries, media_external_ids,
        media_item_genres, media_items, movie_details, tracked_downloads, version_target_episodes,
        version_target_tags, version_targets, virtual_libraries,
    },
};
use marquee_domain::{
    ActivityEventType, ActivityHistoryId, EpisodeId, ExternalIdProvider, GenreId, LibraryId,
    MediaItemId, MediaType, QualityProfileId, TagId, VersionTargetId, VirtualLibraryId,
    VirtualMediaType,
};
use marquee_integrations::http::{HttpClientFactory, redact_urls_in_text};
use marquee_integrations::metadata::{TmdbClient, TmdbDiscoverEntry, TmdbPreferences};

use crate::error::{CoreError, is_unique_violation};
use crate::settings::SettingsService;

const DISCOVER_CACHE_TTL_SECS: i64 = 1800;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DashboardRecentActivity {
    pub id: ActivityHistoryId,
    pub event_type: ActivityEventType,
    pub media_item_id: Option<MediaItemId>,
    pub version_target_id: Option<VersionTargetId>,
    pub title: Option<String>,
    pub quality_tier: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DashboardSummary {
    pub total_libraries: u64,
    pub total_movies: u64,
    pub total_series: u64,
    pub total_anime: u64,
    pub total_targets: u64,
    pub total_files: i64,
    pub total_size_bytes: i64,
    pub missing_monitored_movies: u64,
    pub missing_monitored_episodes: u64,
    pub cutoff_unmet_targets: u64,
    pub active_downloads: u64,
    pub recent_activity: Vec<DashboardRecentActivity>,
    pub upcoming: Vec<CalendarEntryView>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VirtualLibraryRules {
    #[serde(default)]
    pub library_ids: Vec<LibraryId>,
    #[serde(default)]
    pub tag_ids: Vec<TagId>,
    #[serde(default)]
    pub genre_ids: Vec<GenreId>,
    #[serde(default)]
    pub quality_profile_ids: Vec<QualityProfileId>,
    #[serde(default)]
    pub monitored: Option<bool>,
    #[serde(default)]
    pub has_file: Option<bool>,
    #[serde(default)]
    pub cutoff_met: Option<bool>,
    #[serde(default)]
    pub resolutions: Vec<String>,
    #[serde(default)]
    pub hdr_formats: Vec<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub year_min: Option<i32>,
    #[serde(default)]
    pub year_max: Option<i32>,
    #[serde(default)]
    pub search: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VirtualLibraryView {
    pub id: VirtualLibraryId,
    pub name: String,
    pub media_type: VirtualMediaType,
    pub rules: VirtualLibraryRules,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SaveVirtualLibraryInput {
    pub name: String,
    #[serde(default = "default_virtual_media_type")]
    pub media_type: VirtualMediaType,
    #[serde(default)]
    pub rules: VirtualLibraryRules,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_virtual_media_type() -> VirtualMediaType {
    VirtualMediaType::Any
}
fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BrowseSortField {
    #[default]
    SortTitle,
    Year,
    Added,
    Size,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SortDirection {
    #[default]
    Asc,
    Desc,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct LibraryBrowseQuery {
    pub library_id: Option<LibraryId>,
    pub virtual_library_id: Option<VirtualLibraryId>,
    pub media_type: Option<MediaType>,
    pub search: Option<String>,
    pub monitored: Option<bool>,
    pub has_file: Option<bool>,
    pub cutoff_met: Option<bool>,
    pub wanted_missing: Option<bool>,
    pub wanted_cutoff: Option<bool>,
    pub status: Option<String>,
    pub genre_id: Option<GenreId>,
    pub tag_id: Option<TagId>,
    pub quality_profile_id: Option<QualityProfileId>,
    pub resolution: Option<String>,
    pub hdr: Option<String>,
    pub year_min: Option<i32>,
    pub year_max: Option<i32>,
    pub starts_with: Option<String>,
    #[serde(default)]
    pub sort_by: BrowseSortField,
    #[serde(default)]
    pub sort_dir: SortDirection,
    pub page: Option<u64>,
    pub page_size: Option<u64>,
    #[serde(default)]
    pub include_facets: bool,
    #[serde(default)]
    pub include_scrubber: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowseTargetCard {
    pub version_target_id: VersionTargetId,
    pub media_item_id: MediaItemId,
    pub library_id: LibraryId,
    pub media_type: MediaType,
    pub title: String,
    pub sort_title: String,
    pub year: Option<i32>,
    pub status: String,
    pub poster_url: Option<String>,
    pub label: String,
    pub monitored: bool,
    pub quality_profile_id: Option<QualityProfileId>,
    pub file_count: i32,
    pub total_size_bytes: i64,
    pub monitored_episode_count: i32,
    pub available_episode_count: i32,
    pub missing_monitored_count: i32,
    pub best_resolution: Option<String>,
    pub best_hdr: Option<String>,
    pub cutoff_met: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FacetBucket {
    pub value: String,
    pub count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowseFacets {
    pub media_types: Vec<FacetBucket>,
    pub resolutions: Vec<FacetBucket>,
    pub hdr_formats: Vec<FacetBucket>,
    pub statuses: Vec<FacetBucket>,
    pub monitored_count: u64,
    pub unmonitored_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScrubberBucket {
    pub letter: String,
    pub count: u64,
    pub offset: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibraryBrowseResponse {
    pub items: Vec<BrowseTargetCard>,
    pub total: u64,
    pub total_size_bytes: i64,
    pub missing_count: u64,
    pub page: u64,
    pub page_size: u64,
    pub has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub facets: Option<BrowseFacets>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scrubber: Option<Vec<ScrubberBucket>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct WantedFilter {
    pub library_id: Option<LibraryId>,
    pub media_type: Option<MediaType>,
    /// Optional multi-type filter (e.g., `[Series, Anime]` for Sonarr scope).
    #[serde(default)]
    pub media_types: Option<Vec<MediaType>>,
    #[serde(default)]
    pub include_unreleased: bool,
    pub page: Option<u64>,
    pub page_size: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WantedItemView {
    pub version_target_id: VersionTargetId,
    pub media_item_id: MediaItemId,
    pub library_id: LibraryId,
    pub media_type: MediaType,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub episode_id: Option<EpisodeId>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub episode_title: Option<String>,
    pub air_date: Option<String>,
    pub best_resolution: Option<String>,
    pub cutoff_met: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WantedPageResponse {
    pub items: Vec<WantedItemView>,
    pub total: u64,
    pub page: u64,
    pub page_size: u64,
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalendarEntryView {
    pub event_kind: String,
    pub date: String,
    pub media_item_id: MediaItemId,
    pub version_target_id: VersionTargetId,
    pub library_id: LibraryId,
    pub media_type: MediaType,
    pub title: String,
    pub poster_url: Option<String>,
    pub episode_id: Option<EpisodeId>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub episode_title: Option<String>,
    pub monitored: bool,
    pub has_file: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoverEntryView {
    #[serde(flatten)]
    pub entry: TmdbDiscoverEntry,
    pub in_library: bool,
    pub media_item_id: Option<MediaItemId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LookupResultView {
    pub media_type: MediaType,
    pub title: String,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub local_media_item_id: Option<MediaItemId>,
}

#[derive(Clone)]
pub struct ReadModelService {
    db: DbPools,
    settings: SettingsService,
    http: HttpClientFactory,
}

impl ReadModelService {
    pub fn new(db: DbPools, settings: SettingsService, http: HttpClientFactory) -> Self {
        Self { db, settings, http }
    }

    pub async fn dashboard(&self) -> Result<DashboardSummary, CoreError> {
        let conn = self.db.read().conn();
        let backend = conn.get_database_backend();

        let total_libraries = libraries::Entity::find().count(conn).await?;

        let item_agg = conn
            .query_one_raw(Statement::from_string(
                backend,
                "SELECT \
                    CAST(COALESCE(SUM(CASE WHEN media_type = 'movie' THEN 1 ELSE 0 END), 0) AS BIGINT) AS total_movies, \
                    CAST(COALESCE(SUM(CASE WHEN media_type = 'series' THEN 1 ELSE 0 END), 0) AS BIGINT) AS total_series, \
                    CAST(COALESCE(SUM(CASE WHEN media_type = 'anime' THEN 1 ELSE 0 END), 0) AS BIGINT) AS total_anime \
                 FROM media_items",
            ))
            .await?;

        let (total_movies, total_series, total_anime) = if let Some(row) = item_agg {
            (
                row.try_get_by_index::<i64>(0).unwrap_or(0).max(0) as u64,
                row.try_get_by_index::<i64>(1).unwrap_or(0).max(0) as u64,
                row.try_get_by_index::<i64>(2).unwrap_or(0).max(0) as u64,
            )
        } else {
            (0, 0, 0)
        };

        let target_agg = conn
            .query_one_raw(Statement::from_string(
                backend,
                "SELECT \
                    CAST(COUNT(*) AS BIGINT) AS total_targets, \
                    CAST(COALESCE(SUM(vt.file_count), 0) AS BIGINT) AS total_files, \
                    CAST(COALESCE(SUM(vt.total_size_bytes), 0) AS BIGINT) AS total_size_bytes, \
                    CAST(COALESCE(SUM(CASE WHEN vt.monitored = TRUE AND mi.media_type = 'movie' AND vt.file_count = 0 THEN 1 ELSE 0 END), 0) AS BIGINT) AS missing_movies, \
                    CAST(COALESCE(SUM(CASE WHEN vt.monitored = TRUE AND mi.media_type <> 'movie' AND vt.missing_monitored_count > 0 THEN vt.missing_monitored_count ELSE 0 END), 0) AS BIGINT) AS missing_episodes, \
                    CAST(COALESCE(SUM(CASE WHEN vt.monitored = TRUE AND vt.file_count > 0 AND vt.cutoff_met = FALSE THEN 1 ELSE 0 END), 0) AS BIGINT) AS cutoff_unmet \
                 FROM version_targets vt \
                 LEFT JOIN media_items mi ON mi.id = vt.media_item_id",
            ))
            .await?;

        let (
            total_targets,
            total_files,
            total_size_bytes,
            missing_monitored_movies,
            missing_monitored_episodes,
            cutoff_unmet_targets,
        ) = if let Some(row) = target_agg {
            (
                row.try_get_by_index::<i64>(0).unwrap_or(0).max(0) as u64,
                row.try_get_by_index::<i64>(1).unwrap_or(0),
                row.try_get_by_index::<i64>(2).unwrap_or(0),
                row.try_get_by_index::<i64>(3).unwrap_or(0).max(0) as u64,
                row.try_get_by_index::<i64>(4).unwrap_or(0).max(0) as u64,
                row.try_get_by_index::<i64>(5).unwrap_or(0).max(0) as u64,
            )
        } else {
            (0, 0, 0, 0, 0, 0)
        };

        let active_downloads = tracked_downloads::Entity::find()
            .filter(
                tracked_downloads::Column::State
                    .is_not_in(["imported", "failed", "ignored", "removed"]),
            )
            .count(conn)
            .await?;

        let recent_rows = activity_history::Entity::find()
            .order_by_desc(activity_history::Column::CreatedAt)
            .limit(10)
            .all(conn)
            .await?;

        let recent_item_ids: Vec<i64> = recent_rows
            .iter()
            .filter_map(|r| r.media_item_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let item_map = if recent_item_ids.is_empty() {
            HashMap::new()
        } else {
            fetch_media_items_by_ids(conn, &recent_item_ids).await?
        };

        let recent_activity = recent_rows
            .into_iter()
            .map(|r| {
                let title = r
                    .media_item_id
                    .and_then(|mid| item_map.get(&mid))
                    .map(|m| m.title.clone())
                    .or_else(|| {
                        (!r.source_title.is_empty()).then_some(r.source_title)
                    });
                DashboardRecentActivity {
                    id: ActivityHistoryId::new(r.id),
                    event_type: ActivityEventType::from_str(&r.event_type)
                        .unwrap_or(ActivityEventType::Imported),
                    media_item_id: r.media_item_id.map(MediaItemId::new),
                    version_target_id: r.version_target_id.map(VersionTargetId::new),
                    title,
                    quality_tier: r.quality,
                    created_at: r.created_at.with_timezone(&Utc),
                }
            })
            .collect();

        let today = Utc::now().date_naive();
        let next_week = today + Duration::days(7);
        let upcoming = self.calendar(today, next_week, false).await?;

        Ok(DashboardSummary {
            total_libraries,
            total_movies,
            total_series,
            total_anime,
            total_targets,
            total_files,
            total_size_bytes,
            missing_monitored_movies,
            missing_monitored_episodes,
            cutoff_unmet_targets,
            active_downloads,
            recent_activity,
            upcoming,
        })
    }

    // -----------------------------------------------------------------------
    // Virtual Libraries CRUD
    // -----------------------------------------------------------------------

    fn vl_to_view(row: virtual_libraries::Model) -> VirtualLibraryView {
        let media_type =
            VirtualMediaType::from_str(&row.media_type).unwrap_or(VirtualMediaType::Any);
        let rules: VirtualLibraryRules =
            serde_json::from_str(&row.rules_json).unwrap_or_default();
        VirtualLibraryView {
            id: VirtualLibraryId::new(row.id),
            name: row.name,
            media_type,
            rules,
            enabled: row.enabled,
            created_at: row.created_at.with_timezone(&Utc),
            updated_at: row.updated_at.with_timezone(&Utc),
        }
    }

    pub async fn list_virtual_libraries(&self) -> Result<Vec<VirtualLibraryView>, CoreError> {
        let rows = virtual_libraries::Entity::find()
            .order_by_asc(virtual_libraries::Column::Name)
            .all(self.db.read().conn())
            .await?;
        Ok(rows.into_iter().map(Self::vl_to_view).collect())
    }

    pub async fn get_virtual_library(
        &self,
        id: VirtualLibraryId,
    ) -> Result<VirtualLibraryView, CoreError> {
        let row = virtual_libraries::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Virtual library {id} not found")))?;
        Ok(Self::vl_to_view(row))
    }

    pub async fn create_virtual_library(
        &self,
        input: SaveVirtualLibraryInput,
    ) -> Result<VirtualLibraryView, CoreError> {
        let name = input.name.trim().to_string();
        if name.is_empty() || name.len() > 128 {
            return Err(CoreError::validation(
                "Virtual library name must be between 1 and 128 characters",
                Some("name"),
            ));
        }
        let rules_json = serde_json::to_string(&input.rules).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!("Failed serializing virtual library rules: {e}"))
        })?;
        let now = Utc::now().fixed_offset();
        let saved = self
            .db
            .write_tx(|tx| {
                let name = name.clone();
                let rules_json = rules_json.clone();
                Box::pin(async move {
                    let row = virtual_libraries::ActiveModel {
                        name: Set(name),
                        media_type: Set(input.media_type.as_str().to_string()),
                        rules_json: Set(rules_json),
                        enabled: Set(input.enabled),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict(
                                "A virtual library with this name already exists".into(),
                            )
                        } else {
                            CoreError::from(e)
                        }
                    })?;
                    Ok::<_, CoreError>(row)
                })
            })
            .await?;
        Ok(Self::vl_to_view(saved))
    }

    pub async fn update_virtual_library(
        &self,
        id: VirtualLibraryId,
        input: SaveVirtualLibraryInput,
    ) -> Result<VirtualLibraryView, CoreError> {
        let name = input.name.trim().to_string();
        if name.is_empty() || name.len() > 128 {
            return Err(CoreError::validation(
                "Virtual library name must be between 1 and 128 characters",
                Some("name"),
            ));
        }
        let rules_json = serde_json::to_string(&input.rules).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!("Failed serializing virtual library rules: {e}"))
        })?;
        let now = Utc::now().fixed_offset();
        let saved = self
            .db
            .write_tx(|tx| {
                let name = name.clone();
                let rules_json = rules_json.clone();
                Box::pin(async move {
                    let existing = virtual_libraries::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("Virtual library {id} not found"))
                        })?;
                    let mut am: virtual_libraries::ActiveModel = existing.into();
                    am.name = Set(name);
                    am.media_type = Set(input.media_type.as_str().to_string());
                    am.rules_json = Set(rules_json);
                    am.enabled = Set(input.enabled);
                    am.updated_at = Set(now);
                    let row = am.update(tx).await.map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict(
                                "A virtual library with this name already exists".into(),
                            )
                        } else {
                            CoreError::from(e)
                        }
                    })?;
                    Ok::<_, CoreError>(row)
                })
            })
            .await?;
        Ok(Self::vl_to_view(saved))
    }

    pub async fn delete_virtual_library(&self, id: VirtualLibraryId) -> Result<(), CoreError> {
        let deleted = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let res = virtual_libraries::Entity::delete_by_id(id.as_i64())
                        .exec(tx)
                        .await?;
                    Ok::<u64, CoreError>(res.rows_affected)
                })
            })
            .await?;
        if deleted == 0 {
            return Err(CoreError::NotFound(format!(
                "Virtual library {id} not found"
            )));
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Library Browse (with Virtual Library rules, Facets, Scrubber, Pagination)
    // -----------------------------------------------------------------------

    pub async fn browse(
        &self,
        query: LibraryBrowseQuery,
    ) -> Result<LibraryBrowseResponse, CoreError> {
        let conn = self.db.read().conn();
        let backend = conn.get_database_backend();

        let vl = if let Some(vl_id) = query.virtual_library_id {
            let loaded = self.get_virtual_library(vl_id).await?;
            if !loaded.enabled {
                return Ok(empty_browse_response(&query));
            }
            Some(loaded)
        } else {
            None
        };

        // Strict AND intersection between Virtual Library rules and query filters.
        let library_ids: Option<Vec<i64>> = if let Some(lib_id) = query.library_id {
            if let Some(ref v) = vl
                && !v.rules.library_ids.is_empty()
                && !v.rules.library_ids.contains(&lib_id)
            {
                return Ok(empty_browse_response(&query));
            }
            Some(vec![lib_id.as_i64()])
        } else if let Some(ref v) = vl
            && !v.rules.library_ids.is_empty()
        {
            Some(v.rules.library_ids.iter().map(|i| i.as_i64()).collect())
        } else {
            None
        };

        let effective_monitored = match (query.monitored, vl.as_ref().and_then(|v| v.rules.monitored))
        {
            (Some(a), Some(b)) if a != b => return Ok(empty_browse_response(&query)),
            (Some(a), _) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };

        let effective_cutoff = match (query.cutoff_met, vl.as_ref().and_then(|v| v.rules.cutoff_met))
        {
            (Some(a), Some(b)) if a != b => return Ok(empty_browse_response(&query)),
            (Some(a), _) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };

        let effective_has_file = match (query.has_file, vl.as_ref().and_then(|v| v.rules.has_file))
        {
            (Some(a), Some(b)) if a != b => return Ok(empty_browse_response(&query)),
            (Some(a), _) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };

        let quality_profile_ids: Option<Vec<i64>> = if let Some(qp_id) = query.quality_profile_id {
            if let Some(ref v) = vl
                && !v.rules.quality_profile_ids.is_empty()
                && !v.rules.quality_profile_ids.contains(&qp_id)
            {
                return Ok(empty_browse_response(&query));
            }
            Some(vec![qp_id.as_i64()])
        } else if let Some(ref v) = vl
            && !v.rules.quality_profile_ids.is_empty()
        {
            Some(
                v.rules
                    .quality_profile_ids
                    .iter()
                    .map(|i| i.as_i64())
                    .collect(),
            )
        } else {
            None
        };

        let wanted_missing = query.wanted_missing == Some(true);
        if wanted_missing && effective_monitored == Some(false) {
            return Ok(empty_browse_response(&query));
        }

        let wanted_cutoff = query.wanted_cutoff == Some(true);
        if wanted_cutoff
            && (effective_monitored == Some(false)
                || effective_has_file == Some(false)
                || effective_cutoff == Some(true))
        {
            return Ok(empty_browse_response(&query));
        }

        let vl_media_type = vl.as_ref().and_then(|v| match v.media_type {
            VirtualMediaType::Any => None,
            VirtualMediaType::Movie => Some(MediaType::Movie),
            VirtualMediaType::Series => Some(MediaType::Series),
            VirtualMediaType::Anime => Some(MediaType::Anime),
        });
        let effective_media_type = match (query.media_type, vl_media_type) {
            (Some(a), Some(b)) if a != b => return Ok(empty_browse_response(&query)),
            (Some(a), _) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };

        let query_search_lower = query
            .search
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let vl_search_lower = vl
            .as_ref()
            .and_then(|v| v.rules.search.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);

        let query_status = query
            .status
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let vl_status = vl
            .as_ref()
            .and_then(|v| v.rules.status.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let status_filter = match (query_status, vl_status.clone()) {
            (Some(a), Some(b)) if a != b => return Ok(empty_browse_response(&query)),
            (Some(a), _) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };

        let res_filter = query
            .resolution
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let hdr_filter = query
            .hdr
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let vl_resolutions: Vec<String> = vl
            .as_ref()
            .map(|v| {
                v.rules
                    .resolutions
                    .iter()
                    .map(|s| s.to_lowercase())
                    .collect()
            })
            .unwrap_or_default();
        let vl_hdrs: Vec<String> = vl
            .as_ref()
            .map(|v| {
                v.rules
                    .hdr_formats
                    .iter()
                    .map(|s| s.to_lowercase())
                    .collect()
            })
            .unwrap_or_default();

        let year_min = match (query.year_min, vl.as_ref().and_then(|v| v.rules.year_min)) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };
        let year_max = match (query.year_max, vl.as_ref().and_then(|v| v.rules.year_max)) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };
        if let (Some(ymin), Some(ymax)) = (year_min, year_max)
            && ymin > ymax
        {
            return Ok(empty_browse_response(&query));
        }

        let starts_with = query
            .starts_with
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_uppercase());

        let filters = BrowseSqlFilters {
            library_ids,
            quality_profile_ids,
            monitored: effective_monitored,
            cutoff_met: effective_cutoff,
            has_file: effective_has_file,
            wanted_missing,
            wanted_cutoff,
            vl_tag_ids: vl
                .as_ref()
                .map(|v| v.rules.tag_ids.iter().map(|t| t.as_i64()).collect())
                .unwrap_or_default(),
            query_tag_id: query.tag_id.map(|t| t.as_i64()),
            vl_genre_ids: vl
                .as_ref()
                .map(|v| v.rules.genre_ids.iter().map(|g| g.as_i64()).collect())
                .unwrap_or_default(),
            query_genre_id: query.genre_id.map(|g| g.as_i64()),
            vl_media_type: vl_media_type.map(|m| m.as_str()),
            effective_media_type: effective_media_type.map(|m| m.as_str()),
            vl_search: vl_search_lower,
            query_search: query_search_lower,
            vl_status,
            status_filter,
            vl_resolutions,
            res_filter,
            vl_hdrs,
            hdr_filter,
            year_min,
            year_max,
            starts_with,
        };

        let page = query.page.unwrap_or(1).max(1);
        let page_size = query.page_size.unwrap_or(50).clamp(1, 200);
        let offset = (page - 1).saturating_mul(page_size);

        // 1. Single aggregate query for total, total_size_bytes, and missing_count.
        let mut totals_stmt = filters.base_select(BrowseFilterScope::ALL);
        {
            use sea_orm::sea_query::ExprTrait as _;
            totals_stmt
                .expr_as(
                    Expr::col((version_targets::Entity, version_targets::Column::Id))
                        .count()
                        .cast_as(Alias::new("BIGINT")),
                    Alias::new("total"),
                )
                .expr_as(
                    Expr::case(
                        Expr::col((
                            version_targets::Entity,
                            version_targets::Column::TotalSizeBytes,
                        ))
                        .gt(0),
                        Expr::col((
                            version_targets::Entity,
                            version_targets::Column::TotalSizeBytes,
                        )),
                    )
                    .finally(0)
                    .sum()
                    .if_null(0)
                    .cast_as(Alias::new("BIGINT")),
                    Alias::new("total_size_bytes"),
                )
                .expr_as(
                    Expr::case(sql_is_missing_expr(), 1)
                        .finally(0)
                        .sum()
                        .if_null(0)
                        .cast_as(Alias::new("BIGINT")),
                    Alias::new("missing_count"),
                );
        }

        let (total, total_size_bytes, missing_count) = match conn
            .query_one_raw(backend.build(&totals_stmt))
            .await?
        {
            Some(row) => (
                row.try_get_by_index::<i64>(0).unwrap_or(0).max(0) as u64,
                row.try_get_by_index::<i64>(1).unwrap_or(0).max(0),
                row.try_get_by_index::<i64>(2).unwrap_or(0).max(0) as u64,
            ),
            None => (0, 0, 0),
        };

        if total == 0 && !query.include_facets && !query.include_scrubber {
            return Ok(empty_browse_response(&query));
        }

        // 2. Paginated page query with SQL ORDER BY + LIMIT/OFFSET.
        let page_items: Vec<BrowseTargetCard> = if total == 0 || offset >= total {
            Vec::new()
        } else {
            let mut page_stmt = filters.base_select(BrowseFilterScope::ALL);
            page_stmt
                .expr_as(
                    Expr::col((version_targets::Entity, version_targets::Column::Id)),
                    Alias::new("version_target_id"),
                )
                .expr_as(
                    Expr::col((media_items::Entity, media_items::Column::Id)),
                    Alias::new("media_item_id"),
                )
                .expr_as(
                    Expr::col((version_targets::Entity, version_targets::Column::LibraryId)),
                    Alias::new("library_id"),
                )
                .expr_as(
                    Expr::col((media_items::Entity, media_items::Column::MediaType)),
                    Alias::new("media_type"),
                )
                .expr_as(
                    Expr::col((media_items::Entity, media_items::Column::Title)),
                    Alias::new("title"),
                )
                .expr_as(
                    Expr::col((media_items::Entity, media_items::Column::SortTitle)),
                    Alias::new("sort_title"),
                )
                .expr_as(
                    Expr::col((media_items::Entity, media_items::Column::Year)),
                    Alias::new("year"),
                )
                .expr_as(
                    Expr::col((media_items::Entity, media_items::Column::Status)),
                    Alias::new("status"),
                )
                .expr_as(
                    Expr::col((media_items::Entity, media_items::Column::PosterUrl)),
                    Alias::new("poster_url"),
                )
                .expr_as(
                    Expr::col((version_targets::Entity, version_targets::Column::Label)),
                    Alias::new("label"),
                )
                .expr_as(
                    Expr::col((version_targets::Entity, version_targets::Column::Monitored)),
                    Alias::new("monitored"),
                )
                .expr_as(
                    Expr::col((
                        version_targets::Entity,
                        version_targets::Column::QualityProfileId,
                    )),
                    Alias::new("quality_profile_id"),
                )
                .expr_as(
                    Expr::col((version_targets::Entity, version_targets::Column::FileCount)),
                    Alias::new("file_count"),
                )
                .expr_as(
                    Expr::col((
                        version_targets::Entity,
                        version_targets::Column::TotalSizeBytes,
                    )),
                    Alias::new("total_size_bytes"),
                )
                .expr_as(
                    Expr::col((
                        version_targets::Entity,
                        version_targets::Column::MonitoredEpisodeCount,
                    )),
                    Alias::new("monitored_episode_count"),
                )
                .expr_as(
                    Expr::col((
                        version_targets::Entity,
                        version_targets::Column::AvailableEpisodeCount,
                    )),
                    Alias::new("available_episode_count"),
                )
                .expr_as(
                    Expr::col((
                        version_targets::Entity,
                        version_targets::Column::MissingMonitoredCount,
                    )),
                    Alias::new("missing_monitored_count"),
                )
                .expr_as(
                    Expr::col((
                        version_targets::Entity,
                        version_targets::Column::BestResolution,
                    )),
                    Alias::new("best_resolution"),
                )
                .expr_as(
                    Expr::col((version_targets::Entity, version_targets::Column::BestHdr)),
                    Alias::new("best_hdr"),
                )
                .expr_as(
                    Expr::col((version_targets::Entity, version_targets::Column::CutoffMet)),
                    Alias::new("cutoff_met"),
                )
                .expr_as(
                    Expr::col((version_targets::Entity, version_targets::Column::CreatedAt)),
                    Alias::new("created_at"),
                );

            let dir = match query.sort_dir {
                SortDirection::Asc => Order::Asc,
                SortDirection::Desc => Order::Desc,
            };
            let sort_title_lower =
                Func::lower(Expr::col((media_items::Entity, media_items::Column::SortTitle)));
            match query.sort_by {
                BrowseSortField::SortTitle => {
                    page_stmt
                        .order_by_expr(sort_title_lower.into(), dir.clone())
                        .order_by(
                            (version_targets::Entity, version_targets::Column::Id),
                            dir,
                        );
                }
                BrowseSortField::Year => {
                    let nulls = match query.sort_dir {
                        SortDirection::Asc => NullOrdering::First,
                        SortDirection::Desc => NullOrdering::Last,
                    };
                    page_stmt
                        .order_by_with_nulls(
                            (media_items::Entity, media_items::Column::Year),
                            dir.clone(),
                            nulls,
                        )
                        .order_by_expr(sort_title_lower.into(), dir.clone())
                        .order_by(
                            (version_targets::Entity, version_targets::Column::Id),
                            dir,
                        );
                }
                BrowseSortField::Added => {
                    page_stmt
                        .order_by(
                            (version_targets::Entity, version_targets::Column::CreatedAt),
                            dir.clone(),
                        )
                        .order_by(
                            (version_targets::Entity, version_targets::Column::Id),
                            dir,
                        );
                }
                BrowseSortField::Size => {
                    page_stmt
                        .order_by(
                            (
                                version_targets::Entity,
                                version_targets::Column::TotalSizeBytes,
                            ),
                            dir.clone(),
                        )
                        .order_by(
                            (version_targets::Entity, version_targets::Column::Id),
                            dir,
                        );
                }
            }

            page_stmt.limit(page_size).offset(offset);

            let rows = BrowsePageRow::find_by_statement(backend.build(&page_stmt))
                .all(conn)
                .await?;
            rows.into_iter()
                .map(|r| BrowseTargetCard {
                    version_target_id: VersionTargetId::new(r.version_target_id),
                    media_item_id: MediaItemId::new(r.media_item_id),
                    library_id: LibraryId::new(r.library_id),
                    media_type: MediaType::from_str(&r.media_type).unwrap_or(MediaType::Movie),
                    title: r.title,
                    sort_title: r.sort_title,
                    year: r.year,
                    status: r.status,
                    poster_url: r.poster_url,
                    label: r.label,
                    monitored: r.monitored,
                    quality_profile_id: r.quality_profile_id.map(QualityProfileId::new),
                    file_count: r.file_count,
                    total_size_bytes: r.total_size_bytes,
                    monitored_episode_count: r.monitored_episode_count,
                    available_episode_count: r.available_episode_count,
                    missing_monitored_count: r.missing_monitored_count,
                    best_resolution: r.best_resolution,
                    best_hdr: r.best_hdr,
                    cutoff_met: r.cutoff_met,
                    created_at: r.created_at.with_timezone(&Utc),
                })
                .collect()
        };

        // 3. Disjunctive SQL facets (only when requested, typically page 1).
        let facets = if query.include_facets {
            let media_types = query_facet_buckets(
                conn,
                &filters,
                BrowseFilterScope {
                    include_media_type: false,
                    include_status: true,
                    include_res: true,
                    include_hdr: true,
                    include_starts_with: false,
                },
                Expr::col((media_items::Entity, media_items::Column::MediaType)),
                false,
            )
            .await?;
            let statuses = query_facet_buckets(
                conn,
                &filters,
                BrowseFilterScope {
                    include_media_type: true,
                    include_status: false,
                    include_res: true,
                    include_hdr: true,
                    include_starts_with: false,
                },
                Expr::col((media_items::Entity, media_items::Column::Status)),
                false,
            )
            .await?;
            let resolutions = query_facet_buckets(
                conn,
                &filters,
                BrowseFilterScope {
                    include_media_type: true,
                    include_status: true,
                    include_res: false,
                    include_hdr: true,
                    include_starts_with: false,
                },
                Expr::col((
                    version_targets::Entity,
                    version_targets::Column::BestResolution,
                )),
                true,
            )
            .await?;
            let hdr_formats = query_facet_buckets(
                conn,
                &filters,
                BrowseFilterScope {
                    include_media_type: true,
                    include_status: true,
                    include_res: true,
                    include_hdr: false,
                    include_starts_with: false,
                },
                Expr::col((version_targets::Entity, version_targets::Column::BestHdr)),
                true,
            )
            .await?;

            let mut mon_stmt = filters.base_select(BrowseFilterScope::WITHOUT_STARTS_WITH);
            {
                use sea_orm::sea_query::ExprTrait as _;
                mon_stmt
                    .expr_as(
                        Expr::case(
                            Expr::col((version_targets::Entity, version_targets::Column::Monitored))
                                .eq(true),
                            1,
                        )
                        .finally(0)
                        .sum()
                        .if_null(0)
                        .cast_as(Alias::new("BIGINT")),
                        Alias::new("monitored_count"),
                    )
                    .expr_as(
                        Expr::case(
                            Expr::col((version_targets::Entity, version_targets::Column::Monitored))
                                .eq(false),
                            1,
                        )
                        .finally(0)
                        .sum()
                        .if_null(0)
                        .cast_as(Alias::new("BIGINT")),
                        Alias::new("unmonitored_count"),
                    );
            }
            let (monitored_count, unmonitored_count) = match conn
                .query_one_raw(backend.build(&mon_stmt))
                .await?
            {
                Some(row) => (
                    row.try_get_by_index::<i64>(0).unwrap_or(0).max(0) as u64,
                    row.try_get_by_index::<i64>(1).unwrap_or(0).max(0) as u64,
                ),
                None => (0, 0),
            };

            Some(BrowseFacets {
                media_types,
                resolutions,
                hdr_formats,
                statuses,
                monitored_count,
                unmonitored_count,
            })
        } else {
            None
        };

        // 4. SQL alpha scrubber (only when requested).
        let scrubber = if query.include_scrubber {
            let initial_expr = sql_sort_title_initial_expr();
            let mut scrub_stmt = filters.base_select(BrowseFilterScope::WITHOUT_STARTS_WITH);
            {
                use sea_orm::sea_query::ExprTrait as _;
                scrub_stmt
                    .expr_as(initial_expr.clone(), Alias::new("initial"))
                    .expr_as(
                        Expr::col((version_targets::Entity, version_targets::Column::Id))
                            .count()
                            .cast_as(Alias::new("BIGINT")),
                        Alias::new("cnt"),
                    )
                    .add_group_by([initial_expr]);
            }
            let rows = conn.query_all_raw(backend.build(&scrub_stmt)).await?;
            let mut counts: BTreeMap<String, u64> = BTreeMap::new();
            for row in rows {
                let raw_initial: String = row.try_get_by_index(0).unwrap_or_default();
                let cnt: i64 = row.try_get_by_index(1).unwrap_or(0);
                if cnt > 0 {
                    *counts.entry(scrubber_letter(&raw_initial)).or_insert(0) += cnt as u64;
                }
            }
            Some(build_scrubber_buckets(counts, query.sort_dir))
        } else {
            None
        };

        let has_more = offset.saturating_add(page_items.len() as u64) < total;

        Ok(LibraryBrowseResponse {
            items: page_items,
            total,
            total_size_bytes,
            missing_count,
            page,
            page_size,
            has_more,
            facets,
            scrubber,
        })
    }

    pub async fn list_genres(&self) -> Result<Vec<(GenreId, String)>, CoreError> {
        let rows = genres::Entity::find()
            .order_by_asc(genres::Column::Name)
            .all(self.db.read().conn())
            .await?;
        Ok(rows
            .into_iter()
            .map(|g| (GenreId::new(g.id), g.name))
            .collect())
    }

    // -----------------------------------------------------------------------
    // Wanted (Missing & Cutoff Unmet)
    // -----------------------------------------------------------------------

    pub async fn wanted_missing(
        &self,
        filter: WantedFilter,
    ) -> Result<WantedPageResponse, CoreError> {
        let conn = self.db.read().conn();
        let today = Utc::now().date_naive().format("%Y-%m-%d").to_string();

        let mut target_q =
            version_targets::Entity::find().filter(version_targets::Column::Monitored.eq(true));
        if let Some(lib_id) = filter.library_id {
            target_q = target_q.filter(version_targets::Column::LibraryId.eq(lib_id.as_i64()));
        }
        let targets = target_q.all(conn).await?;
        if targets.is_empty() {
            return Ok(empty_wanted_response(&filter));
        }

        let item_ids: Vec<i64> = targets
            .iter()
            .map(|t| t.media_item_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let item_map = fetch_media_items_by_ids(conn, &item_ids).await?;
        let movie_item_ids: Vec<i64> = item_map
            .values()
            .filter(|m| m.media_type == "movie")
            .map(|m| m.id)
            .collect();
        let md_map = if !filter.include_unreleased && !movie_item_ids.is_empty() {
            fetch_movie_details_by_item_ids(conn, &movie_item_ids).await?
        } else {
            HashMap::new()
        };

        let mut results: Vec<WantedItemView> = Vec::new();
        let mut episodic_target_ids: Vec<i64> = Vec::new();
        let mut target_map: HashMap<i64, version_targets::Model> = HashMap::new();

        for t in targets {
            let Some(item) = item_map.get(&t.media_item_id) else {
                continue;
            };
            let mt = MediaType::from_str(&item.media_type).unwrap_or(MediaType::Movie);
            if !wanted_filter_matches_media_type(&filter, mt) {
                continue;
            }
            if mt == MediaType::Movie {
                if t.file_count == 0 {
                    if !filter.include_unreleased && is_movie_unreleased(item, md_map.get(&item.id), &today) {
                        continue;
                    }
                    results.push(WantedItemView {
                        version_target_id: VersionTargetId::new(t.id),
                        media_item_id: MediaItemId::new(item.id),
                        library_id: LibraryId::new(t.library_id),
                        media_type: mt,
                        title: item.title.clone(),
                        year: item.year,
                        poster_url: item.poster_url.clone(),
                        episode_id: None,
                        season_number: None,
                        episode_number: None,
                        episode_title: None,
                        air_date: None,
                        best_resolution: t.best_resolution.clone(),
                        cutoff_met: t.cutoff_met,
                    });
                }
            } else if t.missing_monitored_count > 0 {
                episodic_target_ids.push(t.id);
                target_map.insert(t.id, t);
            }
        }

        if !episodic_target_ids.is_empty() {
            let vte_rows = fetch_vte_by_targets(conn, &episodic_target_ids, false, None).await?;
            let ep_ids: Vec<i64> = vte_rows
                .iter()
                .map(|r| r.episode_id)
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            if !ep_ids.is_empty() {
                let ep_map = fetch_episodes_by_ids(conn, &ep_ids).await?;

                for vte in vte_rows {
                    let (Some(target), Some(ep)) = (
                        target_map.get(&vte.version_target_id),
                        ep_map.get(&vte.episode_id),
                    ) else {
                        continue;
                    };
                    if !filter.include_unreleased {
                        match ep.air_date.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                            None => continue, // TBA episode
                            Some(d) if d > today.as_str() => continue,
                            _ => {}
                        }
                    }
                    let Some(item) = item_map.get(&target.media_item_id) else {
                        continue;
                    };
                    let mt = MediaType::from_str(&item.media_type).unwrap_or(MediaType::Series);
                    results.push(WantedItemView {
                        version_target_id: VersionTargetId::new(target.id),
                        media_item_id: MediaItemId::new(item.id),
                        library_id: LibraryId::new(target.library_id),
                        media_type: mt,
                        title: item.title.clone(),
                        year: item.year,
                        poster_url: item.poster_url.clone(),
                        episode_id: Some(EpisodeId::new(ep.id)),
                        season_number: Some(ep.season_number),
                        episode_number: Some(ep.episode_number),
                        episode_title: ep.title.clone(),
                        air_date: ep.air_date.clone(),
                        best_resolution: target.best_resolution.clone(),
                        cutoff_met: vte.cutoff_met,
                    });
                }
            }
        }

        results.sort_by(|a, b| {
            b.air_date
                .cmp(&a.air_date)
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
                .then_with(|| a.season_number.cmp(&b.season_number))
                .then_with(|| a.episode_number.cmp(&b.episode_number))
        });

        Ok(paginate_wanted(results, &filter))
    }

    pub async fn wanted_cutoff(
        &self,
        filter: WantedFilter,
    ) -> Result<WantedPageResponse, CoreError> {
        let conn = self.db.read().conn();

        let mut target_q = version_targets::Entity::find()
            .filter(version_targets::Column::Monitored.eq(true))
            .filter(version_targets::Column::FileCount.gt(0))
            .filter(version_targets::Column::CutoffMet.eq(false));
        if let Some(lib_id) = filter.library_id {
            target_q = target_q.filter(version_targets::Column::LibraryId.eq(lib_id.as_i64()));
        }
        let targets = target_q.all(conn).await?;
        if targets.is_empty() {
            return Ok(empty_wanted_response(&filter));
        }

        let item_ids: Vec<i64> = targets
            .iter()
            .map(|t| t.media_item_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let item_map = fetch_media_items_by_ids(conn, &item_ids).await?;

        let mut results: Vec<WantedItemView> = Vec::new();
        let mut episodic_target_ids: Vec<i64> = Vec::new();
        let mut target_map: HashMap<i64, version_targets::Model> = HashMap::new();

        for t in targets {
            let Some(item) = item_map.get(&t.media_item_id) else {
                continue;
            };
            let mt = MediaType::from_str(&item.media_type).unwrap_or(MediaType::Movie);
            if !wanted_filter_matches_media_type(&filter, mt) {
                continue;
            }
            if mt == MediaType::Movie {
                results.push(WantedItemView {
                    version_target_id: VersionTargetId::new(t.id),
                    media_item_id: MediaItemId::new(item.id),
                    library_id: LibraryId::new(t.library_id),
                    media_type: mt,
                    title: item.title.clone(),
                    year: item.year,
                    poster_url: item.poster_url.clone(),
                    episode_id: None,
                    season_number: None,
                    episode_number: None,
                    episode_title: None,
                    air_date: None,
                    best_resolution: t.best_resolution.clone(),
                    cutoff_met: false,
                });
            } else {
                episodic_target_ids.push(t.id);
                target_map.insert(t.id, t);
            }
        }

        if !episodic_target_ids.is_empty() {
            let vte_rows =
                fetch_vte_by_targets(conn, &episodic_target_ids, true, Some(false)).await?;
            let ep_ids: Vec<i64> = vte_rows
                .iter()
                .map(|r| r.episode_id)
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            if !ep_ids.is_empty() {
                let ep_map = fetch_episodes_by_ids(conn, &ep_ids).await?;
                for vte in vte_rows {
                    let (Some(target), Some(ep)) = (
                        target_map.get(&vte.version_target_id),
                        ep_map.get(&vte.episode_id),
                    ) else {
                        continue;
                    };
                    let Some(item) = item_map.get(&target.media_item_id) else {
                        continue;
                    };
                    let mt = MediaType::from_str(&item.media_type).unwrap_or(MediaType::Series);
                    results.push(WantedItemView {
                        version_target_id: VersionTargetId::new(target.id),
                        media_item_id: MediaItemId::new(item.id),
                        library_id: LibraryId::new(target.library_id),
                        media_type: mt,
                        title: item.title.clone(),
                        year: item.year,
                        poster_url: item.poster_url.clone(),
                        episode_id: Some(EpisodeId::new(ep.id)),
                        season_number: Some(ep.season_number),
                        episode_number: Some(ep.episode_number),
                        episode_title: ep.title.clone(),
                        air_date: ep.air_date.clone(),
                        best_resolution: target.best_resolution.clone(),
                        cutoff_met: false,
                    });
                }
            }
        }

        results.sort_by(|a, b| {
            a.title
                .to_lowercase()
                .cmp(&b.title.to_lowercase())
                .then_with(|| a.season_number.cmp(&b.season_number))
                .then_with(|| a.episode_number.cmp(&b.episode_number))
        });

        Ok(paginate_wanted(results, &filter))
    }

    // -----------------------------------------------------------------------
    // Calendar & RFC 5545 .ics Feed
    // -----------------------------------------------------------------------

    pub async fn calendar(
        &self,
        start: NaiveDate,
        end: NaiveDate,
        include_unmonitored: bool,
    ) -> Result<Vec<CalendarEntryView>, CoreError> {
        let conn = self.db.read().conn();
        let start_s = start.format("%Y-%m-%d").to_string();
        let end_s = end.format("%Y-%m-%d").to_string();

        let mut target_q = version_targets::Entity::find();
        if !include_unmonitored {
            target_q = target_q.filter(version_targets::Column::Monitored.eq(true));
        }
        let targets = target_q.all(conn).await?;
        if targets.is_empty() {
            return Ok(Vec::new());
        }

        let item_ids: Vec<i64> = targets
            .iter()
            .map(|t| t.media_item_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let item_map = fetch_media_items_by_ids(conn, &item_ids).await?;

        let mut entries: Vec<CalendarEntryView> = Vec::new();

        // 1. Episodes airing in [start, end]
        let mut ep_rows: Vec<episodes::Model> = Vec::new();
        for chunk in item_ids.chunks(IN_CHUNK_SIZE) {
            let mut batch = episodes::Entity::find()
                .filter(episodes::Column::MediaItemId.is_in(chunk.to_vec()))
                .filter(episodes::Column::AirDate.gte(start_s.clone()))
                .filter(episodes::Column::AirDate.lte(end_s.clone()))
                .all(conn)
                .await?;
            ep_rows.append(&mut batch);
        }

        if !ep_rows.is_empty() {
            let ep_ids: Vec<i64> = ep_rows.iter().map(|e| e.id).collect();
            let target_id_set: HashSet<i64> = targets.iter().map(|t| t.id).collect();
            let mut vte_map: HashMap<(i64, i64), version_target_episodes::Model> = HashMap::new();
            for chunk in ep_ids.chunks(IN_CHUNK_SIZE) {
                let rows = version_target_episodes::Entity::find()
                    .filter(version_target_episodes::Column::EpisodeId.is_in(chunk.to_vec()))
                    .all(conn)
                    .await?;
                for r in rows {
                    if target_id_set.contains(&r.version_target_id) {
                        vte_map.insert((r.version_target_id, r.episode_id), r);
                    }
                }
            }

            let mut targets_by_item: HashMap<i64, Vec<&version_targets::Model>> = HashMap::new();
            for t in &targets {
                targets_by_item.entry(t.media_item_id).or_default().push(t);
            }

            for ep in ep_rows {
                let Some(air_date) = ep.air_date.clone() else {
                    continue;
                };
                let Some(item) = item_map.get(&ep.media_item_id) else {
                    continue;
                };
                let mt = MediaType::from_str(&item.media_type).unwrap_or(MediaType::Series);
                if let Some(item_targets) = targets_by_item.get(&ep.media_item_id) {
                    for t in item_targets {
                        let vte = vte_map.get(&(t.id, ep.id));
                        let monitored = vte
                            .map(|v| v.monitored)
                            .unwrap_or(t.monitored && ep.season_number > 0);
                        if !include_unmonitored && !monitored {
                            continue;
                        }
                        entries.push(CalendarEntryView {
                            event_kind: "episode_air".to_string(),
                            date: air_date.clone(),
                            media_item_id: MediaItemId::new(item.id),
                            version_target_id: VersionTargetId::new(t.id),
                            library_id: LibraryId::new(t.library_id),
                            media_type: mt,
                            title: item.title.clone(),
                            poster_url: item.poster_url.clone(),
                            episode_id: Some(EpisodeId::new(ep.id)),
                            season_number: Some(ep.season_number),
                            episode_number: Some(ep.episode_number),
                            episode_title: ep.title.clone(),
                            monitored,
                            has_file: vte.map(|v| v.has_file).unwrap_or(false),
                        });
                    }
                }
            }
        }

        // 2. Movie releases in [start, end]
        let md_map = fetch_movie_details_by_item_ids(conn, &item_ids).await?;

        for t in &targets {
            let Some(item) = item_map.get(&t.media_item_id) else {
                continue;
            };
            if item.media_type != "movie" {
                continue;
            }
            let Some(md) = md_map.get(&item.id) else {
                continue;
            };
            let candidates = [
                ("in_cinemas", md.in_cinemas_date.as_deref()),
                ("digital_release", md.digital_release_date.as_deref()),
                ("physical_release", md.physical_release_date.as_deref()),
            ];
            for (kind, date_opt) in candidates {
                if let Some(d) = date_opt
                    && d >= start_s.as_str()
                    && d <= end_s.as_str()
                {
                    entries.push(CalendarEntryView {
                        event_kind: kind.to_string(),
                        date: d.to_string(),
                        media_item_id: MediaItemId::new(item.id),
                        version_target_id: VersionTargetId::new(t.id),
                        library_id: LibraryId::new(t.library_id),
                        media_type: MediaType::Movie,
                        title: item.title.clone(),
                        poster_url: item.poster_url.clone(),
                        episode_id: None,
                        season_number: None,
                        episode_number: None,
                        episode_title: None,
                        monitored: t.monitored,
                        has_file: t.file_count > 0,
                    });
                }
            }
        }

        entries.sort_by(|a, b| {
            a.date
                .cmp(&b.date)
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
                .then_with(|| a.season_number.cmp(&b.season_number))
                .then_with(|| a.episode_number.cmp(&b.episode_number))
        });

        Ok(entries)
    }

    pub async fn calendar_ics(
        &self,
        start: NaiveDate,
        end: NaiveDate,
        include_unmonitored: bool,
    ) -> Result<String, CoreError> {
        let entries = self.calendar(start, end, include_unmonitored).await?;
        let dtstamp = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
        let mut out = String::new();
        out.push_str("BEGIN:VCALENDAR\r\n");
        out.push_str("VERSION:2.0\r\n");
        out.push_str("PRODID:-//Marquee//Calendar//EN\r\n");
        out.push_str("X-WR-CALNAME:Marquee Calendar\r\n");

        for entry in entries {
            let Ok(date) = NaiveDate::parse_from_str(&entry.date, "%Y-%m-%d") else {
                continue;
            };
            let dtstart = date.format("%Y%m%d").to_string();
            let dtend = (date + Duration::days(1)).format("%Y%m%d").to_string();
            let uid = match entry.episode_id {
                Some(ep_id) => format!(
                    "marquee-ep-{}-target-{}@marquee",
                    ep_id.as_i64(),
                    entry.version_target_id.as_i64()
                ),
                None => format!(
                    "marquee-movie-{}-{}-target-{}@marquee",
                    entry.media_item_id.as_i64(),
                    entry.event_kind,
                    entry.version_target_id.as_i64()
                ),
            };
            let summary = match (entry.season_number, entry.episode_number) {
                (Some(s), Some(e)) => {
                    let ep_t = entry
                        .episode_title
                        .as_deref()
                        .map(|t| format!(" - {t}"))
                        .unwrap_or_default();
                    format!("{} S{:02}E{:02}{}", entry.title, s, e, ep_t)
                }
                _ => format!("{} ({})", entry.title, entry.event_kind.replace('_', " ")),
            };
            out.push_str("BEGIN:VEVENT\r\n");
            out.push_str(&format!("UID:{uid}\r\n"));
            out.push_str(&format!("DTSTAMP:{dtstamp}\r\n"));
            out.push_str(&format!("DTSTART;VALUE=DATE:{dtstart}\r\n"));
            out.push_str(&format!("DTEND;VALUE=DATE:{dtend}\r\n"));
            out.push_str(&format!("SUMMARY:{}\r\n", ics_escape(&summary)));
            out.push_str("END:VEVENT\r\n");
        }

        out.push_str("END:VCALENDAR\r\n");
        Ok(out)
    }

    // -----------------------------------------------------------------------
    // Discover (TMDB Shelves + Library Cross-Reference + DB Cache)
    // -----------------------------------------------------------------------

    pub async fn discover_shelf(
        &self,
        shelf: &str,
        page: u32,
    ) -> Result<Vec<DiscoverEntryView>, CoreError> {
        let page = page.max(1);
        let meta = self.settings.get_metadata().await?;
        let cache_key = format!(
            "tmdb:discover:{shelf}:p{page}:{}:{}:{}",
            meta.settings.language, meta.settings.region, meta.settings.include_adult
        );
        let now = Utc::now().fixed_offset();

        let entries: Vec<TmdbDiscoverEntry> = if let Some(cached) =
            http_metadata_cache::Entity::find_by_id(&cache_key)
                .one(self.db.read().conn())
                .await?
            && cached.expires_at > now
            && let Ok(parsed) = serde_json::from_str::<Vec<TmdbDiscoverEntry>>(&cached.payload_json)
        {
            parsed
        } else {
            let secrets = self.settings.get_metadata_secrets().await?;
            let api_key = secrets.tmdb_api_key.clone().ok_or_else(|| {
                CoreError::validation("TMDB API key is not configured", Some("tmdb_api_key"))
            })?;
            let prefs = TmdbPreferences {
                language: meta.settings.language,
                region: meta.settings.region,
                include_adult: meta.settings.include_adult,
            };
            let client = TmdbClient::new(self.http.clone(), "", SecretString::from(api_key), prefs)
                .map_err(|e| CoreError::validation(e.to_string(), Some("tmdb_api_key")))?;
            let fetched = client
                .fetch_discover_shelf(shelf, page)
                .await
                .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))?;

            if let Ok(payload_json) = serde_json::to_string(&fetched) {
                let expires_at = (Utc::now() + Duration::seconds(DISCOVER_CACHE_TTL_SECS)).fixed_offset();
                let key_clone = cache_key.clone();
                let _ = self
                    .db
                    .write_tx(|tx| {
                        let key = key_clone.clone();
                        let json_str = payload_json.clone();
                        Box::pin(async move {
                            let model = http_metadata_cache::ActiveModel {
                                cache_key: Set(key),
                                etag: Set(None),
                                payload_json: Set(json_str),
                                expires_at: Set(expires_at),
                                updated_at: Set(now),
                            };
                            http_metadata_cache::Entity::insert(model)
                                .on_conflict(
                                    OnConflict::column(http_metadata_cache::Column::CacheKey)
                                        .update_columns([
                                            http_metadata_cache::Column::PayloadJson,
                                            http_metadata_cache::Column::ExpiresAt,
                                            http_metadata_cache::Column::UpdatedAt,
                                        ])
                                        .to_owned(),
                                )
                                .exec_without_returning(tx)
                                .await?;
                            Ok::<(), CoreError>(())
                        })
                    })
                    .await;
            }
            fetched
        };

        // Cross-reference against local catalog external IDs
        let tmdb_ids: Vec<String> = entries.iter().map(|e| e.tmdb_id.to_string()).collect();
        let mut local_map: HashMap<(String, String), i64> = HashMap::new();
        if !tmdb_ids.is_empty() {
            let ext_rows = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::Provider.is_in([
                    ExternalIdProvider::TmdbMovie.as_str(),
                    ExternalIdProvider::TmdbTv.as_str(),
                ]))
                .filter(media_external_ids::Column::ExternalId.is_in(tmdb_ids))
                .all(self.db.read().conn())
                .await?;
            for r in ext_rows {
                local_map.insert((r.provider, r.external_id), r.media_item_id);
            }
        }

        Ok(entries
            .into_iter()
            .map(|entry| {
                let provider = if entry.media_type == "tv" {
                    ExternalIdProvider::TmdbTv.as_str()
                } else {
                    ExternalIdProvider::TmdbMovie.as_str()
                };
                let mid = local_map
                    .get(&(provider.to_string(), entry.tmdb_id.to_string()))
                    .copied()
                    .map(MediaItemId::new);
                DiscoverEntryView {
                    entry,
                    in_library: mid.is_some(),
                    media_item_id: mid,
                }
            })
            .collect())
    }

    /// Lookup movies by search term, TMDB ID, or IMDb ID (checks local catalog and optionally TMDB).
    pub async fn lookup_movies(
        &self,
        term: Option<&str>,
        tmdb_id: Option<i32>,
        imdb_id: Option<&str>,
    ) -> Result<Vec<LookupResultView>, CoreError> {
        let mut results: Vec<LookupResultView> = Vec::new();
        let mut seen_tmdb: HashSet<i32> = HashSet::new();
        let conn = self.db.read().conn();

        // 1. Check local catalog first
        let mut local_ids: Vec<i64> = Vec::new();
        if let Some(tid) = tmdb_id {
            let rows = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::Provider.eq(ExternalIdProvider::TmdbMovie.as_str()))
                .filter(media_external_ids::Column::ExternalId.eq(tid.to_string()))
                .all(conn)
                .await?;
            local_ids.extend(rows.into_iter().map(|r| r.media_item_id));
        }
        if let Some(imdb) = imdb_id.map(str::trim).filter(|s| !s.is_empty()) {
            let rows = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::Provider.eq(ExternalIdProvider::Imdb.as_str()))
                .filter(media_external_ids::Column::ExternalId.eq(imdb))
                .all(conn)
                .await?;
            local_ids.extend(rows.into_iter().map(|r| r.media_item_id));
        }

        let local_items = if !local_ids.is_empty() {
            media_items::Entity::find()
                .filter(media_items::Column::Id.is_in(local_ids))
                .filter(media_items::Column::MediaType.eq(MediaType::Movie.as_str()))
                .all(conn)
                .await?
        } else if let Some(q) = term.map(str::trim).filter(|s| !s.is_empty()) {
            let q_lower = q.to_lowercase();
            media_items::Entity::find()
                .filter(media_items::Column::MediaType.eq(MediaType::Movie.as_str()))
                .all(conn)
                .await?
                .into_iter()
                .filter(|m| m.title.to_lowercase().contains(&q_lower))
                .take(25)
                .collect()
        } else {
            Vec::new()
        };

        if !local_items.is_empty() {
            let ids: Vec<i64> = local_items.iter().map(|m| m.id).collect();
            let exts = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::MediaItemId.is_in(ids))
                .all(conn)
                .await?;
            let mut ext_map: HashMap<i64, Vec<media_external_ids::Model>> = HashMap::new();
            for e in exts {
                ext_map.entry(e.media_item_id).or_default().push(e);
            }
            for item in local_items {
                let item_exts = ext_map.get(&item.id);
                let tid = item_exts.and_then(|list| {
                    list.iter()
                        .find(|e| e.provider == ExternalIdProvider::TmdbMovie.as_str())
                        .and_then(|e| e.external_id.parse::<i32>().ok())
                });
                let imdb = item_exts.and_then(|list| {
                    list.iter()
                        .find(|e| e.provider == ExternalIdProvider::Imdb.as_str())
                        .map(|e| e.external_id.clone())
                });
                if let Some(t) = tid {
                    seen_tmdb.insert(t);
                }
                results.push(LookupResultView {
                    media_type: MediaType::Movie,
                    title: item.title,
                    year: item.year,
                    overview: item.overview,
                    poster_url: item.poster_url,
                    tmdb_id: tid,
                    tvdb_id: None,
                    imdb_id: imdb,
                    local_media_item_id: Some(MediaItemId::new(item.id)),
                });
            }
        }

        // 2. Optionally enrich from TMDB if API key is configured
        let secrets = self.settings.get_metadata_secrets().await?;
        if let Some(api_key) = secrets.tmdb_api_key.clone().filter(|s| !s.is_empty()) {
            let meta = self.settings.get_metadata().await?;
            let prefs = TmdbPreferences {
                language: meta.settings.language,
                region: meta.settings.region,
                include_adult: meta.settings.include_adult,
            };
            if let Ok(client) =
                TmdbClient::new(self.http.clone(), "", SecretString::from(api_key), prefs)
            {
                if let Some(tid) = tmdb_id {
                    if !seen_tmdb.contains(&tid)
                        && let Ok(details) = client.movie_details(tid).await
                    {
                        seen_tmdb.insert(tid);
                        results.push(LookupResultView {
                            media_type: MediaType::Movie,
                            title: details.title,
                            year: details.year,
                            overview: details.overview,
                            poster_url: details.poster_url,
                            tmdb_id: Some(details.tmdb_id),
                            tvdb_id: None,
                            imdb_id: details.imdb_id,
                            local_media_item_id: None,
                        });
                    }
                } else if let Some(q) = term.map(str::trim).filter(|s| !s.is_empty())
                    && let Ok(hits) = client.search_movie(q, None).await
                {
                    for h in hits {
                        if seen_tmdb.insert(h.tmdb_id) {
                            results.push(LookupResultView {
                                media_type: MediaType::Movie,
                                title: h.title,
                                year: h.year,
                                overview: h.overview,
                                poster_url: h.poster_url,
                                tmdb_id: Some(h.tmdb_id),
                                tvdb_id: None,
                                imdb_id: None,
                                local_media_item_id: None,
                            });
                        }
                    }
                }
            }
        }

        Ok(results)
    }

    /// Lookup series/anime by search term, TVDB ID, or TMDB ID (checks local catalog and optionally TMDB).
    pub async fn lookup_series(
        &self,
        term: Option<&str>,
        tvdb_id: Option<i32>,
        tmdb_id: Option<i32>,
        imdb_id: Option<&str>,
    ) -> Result<Vec<LookupResultView>, CoreError> {
        let mut results: Vec<LookupResultView> = Vec::new();
        let mut seen_tmdb: HashSet<i32> = HashSet::new();
        let conn = self.db.read().conn();

        let mut local_ids: Vec<i64> = Vec::new();
        if let Some(tvdb) = tvdb_id {
            let rows = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::Provider.eq(ExternalIdProvider::Tvdb.as_str()))
                .filter(media_external_ids::Column::ExternalId.eq(tvdb.to_string()))
                .all(conn)
                .await?;
            local_ids.extend(rows.into_iter().map(|r| r.media_item_id));
        }
        if let Some(tid) = tmdb_id {
            let rows = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::Provider.eq(ExternalIdProvider::TmdbTv.as_str()))
                .filter(media_external_ids::Column::ExternalId.eq(tid.to_string()))
                .all(conn)
                .await?;
            local_ids.extend(rows.into_iter().map(|r| r.media_item_id));
        }
        if let Some(imdb) = imdb_id.map(str::trim).filter(|s| !s.is_empty()) {
            let rows = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::Provider.eq(ExternalIdProvider::Imdb.as_str()))
                .filter(media_external_ids::Column::ExternalId.eq(imdb))
                .all(conn)
                .await?;
            local_ids.extend(rows.into_iter().map(|r| r.media_item_id));
        }

        let local_items = if !local_ids.is_empty() {
            media_items::Entity::find()
                .filter(media_items::Column::Id.is_in(local_ids))
                .filter(media_items::Column::MediaType.is_in([
                    MediaType::Series.as_str(),
                    MediaType::Anime.as_str(),
                ]))
                .all(conn)
                .await?
        } else if let Some(q) = term.map(str::trim).filter(|s| !s.is_empty()) {
            let q_lower = q.to_lowercase();
            media_items::Entity::find()
                .filter(media_items::Column::MediaType.is_in([
                    MediaType::Series.as_str(),
                    MediaType::Anime.as_str(),
                ]))
                .all(conn)
                .await?
                .into_iter()
                .filter(|m| m.title.to_lowercase().contains(&q_lower))
                .take(25)
                .collect()
        } else {
            Vec::new()
        };

        if !local_items.is_empty() {
            let ids: Vec<i64> = local_items.iter().map(|m| m.id).collect();
            let exts = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::MediaItemId.is_in(ids))
                .all(conn)
                .await?;
            let mut ext_map: HashMap<i64, Vec<media_external_ids::Model>> = HashMap::new();
            for e in exts {
                ext_map.entry(e.media_item_id).or_default().push(e);
            }
            for item in local_items {
                let item_exts = ext_map.get(&item.id);
                let tid = item_exts.and_then(|list| {
                    list.iter()
                        .find(|e| e.provider == ExternalIdProvider::TmdbTv.as_str())
                        .and_then(|e| e.external_id.parse::<i32>().ok())
                });
                let tvdb = item_exts.and_then(|list| {
                    list.iter()
                        .find(|e| e.provider == ExternalIdProvider::Tvdb.as_str())
                        .and_then(|e| e.external_id.parse::<i32>().ok())
                });
                let imdb = item_exts.and_then(|list| {
                    list.iter()
                        .find(|e| e.provider == ExternalIdProvider::Imdb.as_str())
                        .map(|e| e.external_id.clone())
                });
                if let Some(t) = tid {
                    seen_tmdb.insert(t);
                }
                let mt = MediaType::from_str(&item.media_type).unwrap_or(MediaType::Series);
                results.push(LookupResultView {
                    media_type: mt,
                    title: item.title,
                    year: item.year,
                    overview: item.overview,
                    poster_url: item.poster_url,
                    tmdb_id: tid,
                    tvdb_id: tvdb,
                    imdb_id: imdb,
                    local_media_item_id: Some(MediaItemId::new(item.id)),
                });
            }
        }

        let secrets = self.settings.get_metadata_secrets().await?;
        if let Some(api_key) = secrets.tmdb_api_key.clone().filter(|s| !s.is_empty()) {
            let meta = self.settings.get_metadata().await?;
            let prefs = TmdbPreferences {
                language: meta.settings.language,
                region: meta.settings.region,
                include_adult: meta.settings.include_adult,
            };
            if let Ok(client) =
                TmdbClient::new(self.http.clone(), "", SecretString::from(api_key), prefs)
            {
                if let Some(tvdb) = tvdb_id {
                    if let Ok(Some(hit)) = client.find_tv_by_tvdb_id(tvdb).await
                        && seen_tmdb.insert(hit.tmdb_id)
                    {
                        results.push(LookupResultView {
                            media_type: MediaType::Series,
                            title: hit.title,
                            year: hit.year,
                            overview: hit.overview,
                            poster_url: hit.poster_url,
                            tmdb_id: Some(hit.tmdb_id),
                            tvdb_id: Some(tvdb),
                            imdb_id: None,
                            local_media_item_id: None,
                        });
                    }
                } else if let Some(imdb) = imdb_id.map(str::trim).filter(|s| !s.is_empty()) {
                    if let Ok(Some(hit)) = client.find_tv_by_imdb_id(imdb).await
                        && seen_tmdb.insert(hit.tmdb_id)
                    {
                        results.push(LookupResultView {
                            media_type: MediaType::Series,
                            title: hit.title,
                            year: hit.year,
                            overview: hit.overview,
                            poster_url: hit.poster_url,
                            tmdb_id: Some(hit.tmdb_id),
                            tvdb_id: None,
                            imdb_id: Some(imdb.to_string()),
                            local_media_item_id: None,
                        });
                    }
                } else if let Some(tid) = tmdb_id {
                    if !seen_tmdb.contains(&tid)
                        && let Ok(details) = client.tv_details(tid).await
                    {
                        seen_tmdb.insert(tid);
                        results.push(LookupResultView {
                            media_type: MediaType::Series,
                            title: details.title,
                            year: details.year,
                            overview: details.overview,
                            poster_url: details.poster_url,
                            tmdb_id: Some(details.tmdb_id),
                            tvdb_id: details.tvdb_id,
                            imdb_id: details.imdb_id,
                            local_media_item_id: None,
                        });
                    }
                } else if let Some(q) = term.map(str::trim).filter(|s| !s.is_empty())
                    && let Ok(hits) = client.search_tv(q, None).await
                {
                    for h in hits {
                        if seen_tmdb.insert(h.tmdb_id) {
                            results.push(LookupResultView {
                                media_type: MediaType::Series,
                                title: h.title,
                                year: h.year,
                                overview: h.overview,
                                poster_url: h.poster_url,
                                tmdb_id: Some(h.tmdb_id),
                                tvdb_id: None,
                                imdb_id: None,
                                local_media_item_id: None,
                            });
                        }
                    }
                }
            }
        }

        Ok(results)
    }
}

fn empty_browse_response(query: &LibraryBrowseQuery) -> LibraryBrowseResponse {
    let page = query.page.unwrap_or(1).max(1);
    let page_size = query.page_size.unwrap_or(50).clamp(1, 200);
    LibraryBrowseResponse {
        items: Vec::new(),
        total: 0,
        total_size_bytes: 0,
        missing_count: 0,
        page,
        page_size,
        has_more: false,
        facets: query.include_facets.then(|| BrowseFacets {
            media_types: Vec::new(),
            resolutions: Vec::new(),
            hdr_formats: Vec::new(),
            statuses: Vec::new(),
            monitored_count: 0,
            unmonitored_count: 0,
        }),
        scrubber: query.include_scrubber.then(Vec::new),
    }
}

fn empty_wanted_response(filter: &WantedFilter) -> WantedPageResponse {
    let page = filter.page.unwrap_or(1).max(1);
    let page_size = filter.page_size.unwrap_or(50).clamp(1, 200);
    WantedPageResponse {
        items: Vec::new(),
        total: 0,
        page,
        page_size,
        has_more: false,
    }
}

fn paginate_wanted(items: Vec<WantedItemView>, filter: &WantedFilter) -> WantedPageResponse {
    let total = items.len() as u64;
    let page = filter.page.unwrap_or(1).max(1);
    let page_size = filter.page_size.unwrap_or(50).clamp(1, 200);
    let offset = ((page - 1) * page_size) as usize;
    let page_items: Vec<WantedItemView> = items
        .into_iter()
        .skip(offset)
        .take(page_size as usize)
        .collect();
    let has_more = (offset as u64 + page_items.len() as u64) < total;
    WantedPageResponse {
        items: page_items,
        total,
        page,
        page_size,
        has_more,
    }
}

#[derive(Debug, FromQueryResult)]
struct BrowsePageRow {
    version_target_id: i64,
    media_item_id: i64,
    library_id: i64,
    media_type: String,
    title: String,
    sort_title: String,
    year: Option<i32>,
    status: String,
    poster_url: Option<String>,
    label: String,
    monitored: bool,
    quality_profile_id: Option<i64>,
    file_count: i32,
    total_size_bytes: i64,
    monitored_episode_count: i32,
    available_episode_count: i32,
    missing_monitored_count: i32,
    best_resolution: Option<String>,
    best_hdr: Option<String>,
    cutoff_met: bool,
    created_at: sea_orm::prelude::DateTimeWithTimeZone,
}

#[derive(Debug, Clone, Copy)]
struct BrowseFilterScope {
    include_media_type: bool,
    include_status: bool,
    include_res: bool,
    include_hdr: bool,
    include_starts_with: bool,
}

impl BrowseFilterScope {
    const ALL: Self = Self {
        include_media_type: true,
        include_status: true,
        include_res: true,
        include_hdr: true,
        include_starts_with: true,
    };

    const WITHOUT_STARTS_WITH: Self = Self {
        include_media_type: true,
        include_status: true,
        include_res: true,
        include_hdr: true,
        include_starts_with: false,
    };
}

struct BrowseSqlFilters {
    library_ids: Option<Vec<i64>>,
    quality_profile_ids: Option<Vec<i64>>,
    monitored: Option<bool>,
    cutoff_met: Option<bool>,
    has_file: Option<bool>,
    wanted_missing: bool,
    wanted_cutoff: bool,
    vl_tag_ids: Vec<i64>,
    query_tag_id: Option<i64>,
    vl_genre_ids: Vec<i64>,
    query_genre_id: Option<i64>,
    vl_media_type: Option<&'static str>,
    effective_media_type: Option<&'static str>,
    vl_search: Option<String>,
    query_search: Option<String>,
    vl_status: Option<String>,
    status_filter: Option<String>,
    vl_resolutions: Vec<String>,
    res_filter: Option<String>,
    vl_hdrs: Vec<String>,
    hdr_filter: Option<String>,
    year_min: Option<i32>,
    year_max: Option<i32>,
    starts_with: Option<String>,
}

fn escape_like_contains(needle: &str) -> String {
    let mut out = String::with_capacity(needle.len() + 4);
    out.push('%');
    for ch in needle.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('%');
    out
}

fn sql_is_missing_expr() -> SimpleExpr {
    use sea_orm::sea_query::ExprTrait as _;
    Expr::col((version_targets::Entity, version_targets::Column::Monitored))
        .eq(true)
        .and(
            Expr::col((
                version_targets::Entity,
                version_targets::Column::MissingMonitoredCount,
            ))
            .gt(0)
            .or(
                Expr::col((version_targets::Entity, version_targets::Column::FileCount))
                    .eq(0)
                    .and(
                        Expr::col((
                            version_targets::Entity,
                            version_targets::Column::MonitoredEpisodeCount,
                        ))
                        .eq(0),
                    ),
            ),
        )
}

fn sql_sort_title_initial_expr() -> SimpleExpr {
    // Use SQL integer literals (`Expr::cust("1")`) rather than bind parameters (`Expr::val(1)`)
    // so PostgreSQL sees identical ASTs in `SELECT` and `GROUP BY` instead of `$1, $2` vs `$3, $4`.
    let trimmed = Func::cust(Alias::new("TRIM"))
        .arg(Expr::col((media_items::Entity, media_items::Column::SortTitle)));
    let first = Func::cust(Alias::new("SUBSTR"))
        .arg(trimmed)
        .arg(Expr::cust("1"))
        .arg(Expr::cust("1"));
    Func::upper(first).into()
}

const ASCII_LETTERS: [&str; 26] = [
    "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R", "S",
    "T", "U", "V", "W", "X", "Y", "Z",
];

impl BrowseSqlFilters {
    fn base_select(&self, scope: BrowseFilterScope) -> SelectStatement {
        use sea_orm::sea_query::ExprTrait as _;
        let mut stmt = Query::select();
        stmt.from(version_targets::Entity).inner_join(
            media_items::Entity,
            Expr::col((media_items::Entity, media_items::Column::Id))
                .equals((version_targets::Entity, version_targets::Column::MediaItemId)),
        );

        if let Some(ref ids) = self.library_ids {
            if ids.len() == 1 {
                stmt.and_where(
                    Expr::col((version_targets::Entity, version_targets::Column::LibraryId))
                        .eq(ids[0]),
                );
            } else {
                stmt.and_where(
                    Expr::col((version_targets::Entity, version_targets::Column::LibraryId))
                        .is_in(ids.iter().copied()),
                );
            }
        }
        if let Some(ref ids) = self.quality_profile_ids {
            if ids.len() == 1 {
                stmt.and_where(
                    Expr::col((
                        version_targets::Entity,
                        version_targets::Column::QualityProfileId,
                    ))
                    .eq(ids[0]),
                );
            } else {
                stmt.and_where(
                    Expr::col((
                        version_targets::Entity,
                        version_targets::Column::QualityProfileId,
                    ))
                    .is_in(ids.iter().copied()),
                );
            }
        }
        if let Some(m) = self.monitored {
            stmt.and_where(
                Expr::col((version_targets::Entity, version_targets::Column::Monitored)).eq(m),
            );
        }
        if let Some(cm) = self.cutoff_met {
            stmt.and_where(
                Expr::col((version_targets::Entity, version_targets::Column::CutoffMet)).eq(cm),
            );
        }
        if let Some(hf) = self.has_file {
            if hf {
                stmt.and_where(
                    Expr::col((version_targets::Entity, version_targets::Column::FileCount)).gt(0),
                );
            } else {
                stmt.and_where(
                    Expr::col((version_targets::Entity, version_targets::Column::FileCount)).eq(0),
                );
            }
        }
        if self.wanted_missing {
            stmt.and_where(sql_is_missing_expr());
        }
        if self.wanted_cutoff {
            stmt.and_where(
                Expr::col((version_targets::Entity, version_targets::Column::Monitored))
                    .eq(true)
                    .and(
                        Expr::col((version_targets::Entity, version_targets::Column::FileCount))
                            .gt(0),
                    )
                    .and(
                        Expr::col((version_targets::Entity, version_targets::Column::CutoffMet))
                            .eq(false),
                    )
                    .and(
                        Expr::col((
                            version_targets::Entity,
                            version_targets::Column::MissingMonitoredCount,
                        ))
                        .eq(0),
                    ),
            );
        }

        if !self.vl_tag_ids.is_empty() {
            let mut sub = Query::select();
            sub.expr(Expr::val(1))
                .from(version_target_tags::Entity)
                .and_where(
                    Expr::col((
                        version_target_tags::Entity,
                        version_target_tags::Column::VersionTargetId,
                    ))
                    .equals((version_targets::Entity, version_targets::Column::Id)),
                )
                .and_where(
                    Expr::col((
                        version_target_tags::Entity,
                        version_target_tags::Column::TagId,
                    ))
                    .is_in(self.vl_tag_ids.iter().copied()),
                );
            stmt.and_where(Expr::exists(sub));
        }
        if let Some(tid) = self.query_tag_id {
            let mut sub = Query::select();
            sub.expr(Expr::val(1))
                .from(version_target_tags::Entity)
                .and_where(
                    Expr::col((
                        version_target_tags::Entity,
                        version_target_tags::Column::VersionTargetId,
                    ))
                    .equals((version_targets::Entity, version_targets::Column::Id)),
                )
                .and_where(
                    Expr::col((
                        version_target_tags::Entity,
                        version_target_tags::Column::TagId,
                    ))
                    .eq(tid),
                );
            stmt.and_where(Expr::exists(sub));
        }
        if !self.vl_genre_ids.is_empty() {
            let mut sub = Query::select();
            sub.expr(Expr::val(1))
                .from(media_item_genres::Entity)
                .and_where(
                    Expr::col((
                        media_item_genres::Entity,
                        media_item_genres::Column::MediaItemId,
                    ))
                    .equals((media_items::Entity, media_items::Column::Id)),
                )
                .and_where(
                    Expr::col((
                        media_item_genres::Entity,
                        media_item_genres::Column::GenreId,
                    ))
                    .is_in(self.vl_genre_ids.iter().copied()),
                );
            stmt.and_where(Expr::exists(sub));
        }
        if let Some(gid) = self.query_genre_id {
            let mut sub = Query::select();
            sub.expr(Expr::val(1))
                .from(media_item_genres::Entity)
                .and_where(
                    Expr::col((
                        media_item_genres::Entity,
                        media_item_genres::Column::MediaItemId,
                    ))
                    .equals((media_items::Entity, media_items::Column::Id)),
                )
                .and_where(
                    Expr::col((
                        media_item_genres::Entity,
                        media_item_genres::Column::GenreId,
                    ))
                    .eq(gid),
                );
            stmt.and_where(Expr::exists(sub));
        }

        // Virtual library rules always apply (even for disjunctive facets).
        if let Some(vmt) = self.vl_media_type {
            stmt.and_where(
                Expr::col((media_items::Entity, media_items::Column::MediaType)).eq(vmt),
            );
        }
        for needle in [&self.vl_search, &self.query_search].into_iter().flatten() {
            let pattern = escape_like_contains(needle);
            let title_match = Expr::expr(Func::lower(Expr::col((
                media_items::Entity,
                media_items::Column::Title,
            ))))
            .like(LikeExpr::new(pattern.clone()).escape('\\'));
            let sort_match = Expr::expr(Func::lower(Expr::col((
                media_items::Entity,
                media_items::Column::SortTitle,
            ))))
            .like(LikeExpr::new(pattern).escape('\\'));
            stmt.and_where(title_match.or(sort_match));
        }
        if !self.vl_resolutions.is_empty() {
            stmt.and_where(
                Expr::expr(Func::lower(Expr::col((
                    version_targets::Entity,
                    version_targets::Column::BestResolution,
                ))))
                .is_in(self.vl_resolutions.iter().cloned()),
            );
        }
        if !self.vl_hdrs.is_empty() {
            stmt.and_where(
                Expr::expr(Func::lower(Expr::col((
                    version_targets::Entity,
                    version_targets::Column::BestHdr,
                ))))
                .is_in(self.vl_hdrs.iter().cloned()),
            );
        }
        if let Some(ref vst) = self.vl_status {
            stmt.and_where(
                Expr::expr(Func::lower(Expr::col((
                    media_items::Entity,
                    media_items::Column::Status,
                ))))
                .eq(vst.clone()),
            );
        }
        if let Some(ymin) = self.year_min {
            stmt.and_where(Expr::col((media_items::Entity, media_items::Column::Year)).gte(ymin));
        }
        if let Some(ymax) = self.year_max {
            stmt.and_where(Expr::col((media_items::Entity, media_items::Column::Year)).lte(ymax));
        }

        // Disjunctive query filters.
        if scope.include_media_type
            && let Some(mt) = self.effective_media_type
        {
            stmt.and_where(Expr::col((media_items::Entity, media_items::Column::MediaType)).eq(mt));
        }
        if scope.include_status
            && let Some(ref st) = self.status_filter
        {
            stmt.and_where(
                Expr::expr(Func::lower(Expr::col((
                    media_items::Entity,
                    media_items::Column::Status,
                ))))
                .eq(st.clone()),
            );
        }
        if scope.include_res
            && let Some(ref rf) = self.res_filter
        {
            stmt.and_where(
                Expr::expr(Func::lower(Expr::col((
                    version_targets::Entity,
                    version_targets::Column::BestResolution,
                ))))
                .eq(rf.clone()),
            );
        }
        if scope.include_hdr
            && let Some(ref hf) = self.hdr_filter
        {
            stmt.and_where(
                Expr::expr(Func::lower(Expr::col((
                    version_targets::Entity,
                    version_targets::Column::BestHdr,
                ))))
                .eq(hf.clone()),
            );
        }

        if scope.include_starts_with
            && let Some(ref sw) = self.starts_with
        {
            let initial = sql_sort_title_initial_expr();
            if sw == "#" {
                stmt.and_where(Expr::expr(initial).is_not_in(ASCII_LETTERS));
            } else if sw.len() == 1 && sw.as_bytes()[0].is_ascii_uppercase() {
                stmt.and_where(Expr::expr(initial).eq(sw.clone()));
            } else {
                // Non-scrubber value cannot match any scrubber_letter().
                stmt.and_where(Expr::val(1).eq(0));
            }
        }

        stmt
    }
}

async fn query_facet_buckets(
    conn: &sea_orm::DatabaseConnection,
    filters: &BrowseSqlFilters,
    scope: BrowseFilterScope,
    col_expr: SimpleExpr,
    skip_nulls: bool,
) -> Result<Vec<FacetBucket>, CoreError> {
    use sea_orm::sea_query::ExprTrait as _;
    let backend = conn.get_database_backend();
    let mut stmt = filters.base_select(scope);
    if skip_nulls {
        stmt.and_where(Expr::expr(col_expr.clone()).is_not_null());
    }
    stmt.expr_as(col_expr.clone(), Alias::new("val"))
        .expr_as(
            Expr::col((version_targets::Entity, version_targets::Column::Id))
                .count()
                .cast_as(Alias::new("BIGINT")),
            Alias::new("cnt"),
        )
        .add_group_by([col_expr]);

    let rows = conn.query_all_raw(backend.build(&stmt)).await?;
    let mut map: BTreeMap<String, u64> = BTreeMap::new();
    for row in rows {
        let val: Option<String> = row.try_get_by_index(0).ok();
        let cnt: i64 = row.try_get_by_index(1).unwrap_or(0);
        if let Some(v) = val
            && cnt > 0
        {
            *map.entry(v).or_insert(0) += cnt as u64;
        }
    }
    Ok(map
        .into_iter()
        .map(|(value, count)| FacetBucket { value, count })
        .collect())
}

fn scrubber_letter(sort_title: &str) -> String {
    match sort_title.trim().chars().next() {
        Some(ch) if ch.is_ascii_alphabetic() => ch.to_ascii_uppercase().to_string(),
        _ => "#".to_string(),
    }
}

fn build_scrubber_buckets(
    mut counts: BTreeMap<String, u64>,
    sort_dir: SortDirection,
) -> Vec<ScrubberBucket> {
    let mut ordered: Vec<(String, u64)> = Vec::with_capacity(counts.len());
    let hash_count = counts.remove("#");
    match sort_dir {
        SortDirection::Asc => {
            if let Some(hc) = hash_count {
                ordered.push(("#".to_string(), hc));
            }
            ordered.extend(counts);
        }
        SortDirection::Desc => {
            ordered.extend(counts.into_iter().rev());
            if let Some(hc) = hash_count {
                ordered.push(("#".to_string(), hc));
            }
        }
    }
    let mut buckets = Vec::with_capacity(ordered.len());
    let mut offset = 0u64;
    for (letter, count) in ordered {
        buckets.push(ScrubberBucket {
            letter,
            count,
            offset,
        });
        offset += count;
    }
    buckets
}

const IN_CHUNK_SIZE: usize = 500;

fn wanted_filter_matches_media_type(filter: &WantedFilter, mt: MediaType) -> bool {
    if let Some(req_mt) = filter.media_type
        && mt != req_mt
    {
        return false;
    }
    if let Some(ref allowed) = filter.media_types
        && !allowed.is_empty()
        && !allowed.contains(&mt)
    {
        return false;
    }
    true
}

fn is_movie_unreleased(
    item: &media_items::Model,
    details: Option<&movie_details::Model>,
    today: &str,
) -> bool {
    if let Some(md) = details {
        let dates = [
            md.digital_release_date.as_deref(),
            md.physical_release_date.as_deref(),
            md.in_cinemas_date.as_deref(),
        ];
        let known_dates: Vec<&str> = dates
            .into_iter()
            .flatten()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if !known_dates.is_empty() {
            return known_dates.into_iter().all(|d| d > today);
        }
    }
    let st = item.status.trim().to_ascii_lowercase();
    matches!(st.as_str(), "announced" | "tba" | "in_production" | "planned")
}

async fn fetch_media_items_by_ids(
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

async fn fetch_episodes_by_ids(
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

async fn fetch_movie_details_by_item_ids(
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

async fn fetch_vte_by_targets(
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

fn ics_escape(input: &str) -> String {
    input
        .replace('\\', "\\\\")
        .replace(';', "\\;")
        .replace(',', "\\,")
        .replace('\n', "\\n")
        .replace('\r', "")
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::sea_query::PostgresQueryBuilder;

    #[test]
    fn scrubber_group_by_matches_select_expression_on_postgres() {
        let initial_expr = sql_sort_title_initial_expr();
        let mut stmt = Query::select();
        {
            use sea_orm::sea_query::ExprTrait as _;
            stmt.from(version_targets::Entity)
                .inner_join(
                    media_items::Entity,
                    Expr::col((media_items::Entity, media_items::Column::Id))
                        .equals((version_targets::Entity, version_targets::Column::MediaItemId)),
                )
                .expr_as(initial_expr.clone(), Alias::new("initial"))
                .expr_as(
                    Expr::col((version_targets::Entity, version_targets::Column::Id))
                        .count()
                        .cast_as(Alias::new("BIGINT")),
                    Alias::new("cnt"),
                )
                .add_group_by([initial_expr]);
        }
        let (sql, values) = stmt.build(PostgresQueryBuilder);
        assert!(
            values.0.is_empty(),
            "scrubber SELECT/GROUP BY must not introduce positional bind params: {sql}"
        );
        let expected = r#"UPPER(SUBSTR(TRIM("media_items"."sort_title"), 1, 1))"#;
        assert!(
            sql.contains(&format!(r#"SELECT {expected} AS "initial""#)),
            "unexpected SELECT SQL: {sql}"
        );
        assert!(
            sql.ends_with(&format!("GROUP BY {expected}")),
            "GROUP BY must match SELECT expression identically for PostgreSQL: {sql}"
        );
    }
}
