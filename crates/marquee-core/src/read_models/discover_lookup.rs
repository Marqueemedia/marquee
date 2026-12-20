use std::collections::{BTreeSet, HashMap, HashSet};
use std::str::FromStr;

use marquee_db::entities::{
    import_list_items, import_lists, media_aliases, media_external_ids, media_items,
    media_requests, user_watchlist_items, version_targets,
};
use marquee_domain::{
    ExternalIdProvider, ImportListId, MediaItemId, MediaType, QualityProfileId, RequestStatus,
    UserId,
};
use marquee_integrations::http::redact_urls_in_text;
use marquee_integrations::metadata::TmdbDiscoverEntry;
use sea_orm::sea_query::{Expr, Query};
use sea_orm::{
    ColumnTrait, Condition, EntityTrait, QueryFilter, QueryOrder, QuerySelect,
};

use super::ReadModelService;
use super::browse::sql_flexible_text_match;
use super::types::{
    DiscoverCreditView, DiscoverDetailView, DiscoverEntryView, DiscoverSeasonSummaryView,
    DiscoverShelfCatalogEntry, LookupResultView,
};
use crate::error::CoreError;

const LOCAL_LOOKUP_LIMIT: u64 = 25;
const MAX_DISCOVER_PAGE: u32 = 500;
const ALLOWED_DISCOVER_SHELVES: &[&str] = &[
    "trending",
    "digital",
    "theaters",
    "physical",
    "upcoming",
    "tv",
    "watchlist",
];

fn request_status_rank(status: RequestStatus) -> u8 {
    match status {
        RequestStatus::Available => 5,
        RequestStatus::PartiallyAvailable => 4,
        RequestStatus::Processing => 3,
        RequestStatus::Approved => 2,
        RequestStatus::Pending => 1,
        RequestStatus::Failed | RequestStatus::Declined | RequestStatus::Cancelled => 0,
    }
}

impl ReadModelService {
    /// Returns all built-in Discover shelves plus enabled Import Lists marked `show_on_discover`.
    /// Reads exclusively from `ReadDb` (zero network calls).
    pub async fn list_discover_shelves_catalog(
        &self,
    ) -> Result<Vec<DiscoverShelfCatalogEntry>, CoreError> {
        let mut out = vec![
            DiscoverShelfCatalogEntry {
                id: "watchlist".to_string(),
                label: "Your Watchlist".to_string(),
                builtin: true,
                provider: None,
                import_list_id: None,
                last_synced_at: None,
                item_count: None,
            },
            DiscoverShelfCatalogEntry {
                id: "trending".to_string(),
                label: "Trending".to_string(),
                builtin: true,
                provider: None,
                import_list_id: None,
                last_synced_at: None,
                item_count: None,
            },
            DiscoverShelfCatalogEntry {
                id: "digital".to_string(),
                label: "Digital / Streaming".to_string(),
                builtin: true,
                provider: None,
                import_list_id: None,
                last_synced_at: None,
                item_count: None,
            },
            DiscoverShelfCatalogEntry {
                id: "theaters".to_string(),
                label: "In Theaters".to_string(),
                builtin: true,
                provider: None,
                import_list_id: None,
                last_synced_at: None,
                item_count: None,
            },
            DiscoverShelfCatalogEntry {
                id: "physical".to_string(),
                label: "4K Blu-ray / Physical".to_string(),
                builtin: true,
                provider: None,
                import_list_id: None,
                last_synced_at: None,
                item_count: None,
            },
            DiscoverShelfCatalogEntry {
                id: "upcoming".to_string(),
                label: "Upcoming".to_string(),
                builtin: true,
                provider: None,
                import_list_id: None,
                last_synced_at: None,
                item_count: None,
            },
            DiscoverShelfCatalogEntry {
                id: "tv".to_string(),
                label: "New TV".to_string(),
                builtin: true,
                provider: None,
                import_list_id: None,
                last_synced_at: None,
                item_count: None,
            },
        ];

        let custom_rows = import_lists::Entity::find()
            .filter(import_lists::Column::Enabled.eq(true))
            .filter(import_lists::Column::ShowOnDiscover.eq(true))
            .order_by_asc(import_lists::Column::DiscoverSortOrder)
            .order_by_asc(import_lists::Column::Name)
            .all(self.db.read().conn())
            .await?;
        for row in custom_rows {
            out.push(DiscoverShelfCatalogEntry {
                id: format!("list:{}", row.id),
                label: row.name,
                builtin: false,
                provider: Some(row.provider),
                import_list_id: Some(ImportListId::new(row.id)),
                last_synced_at: row.last_synced_at.map(|t| t.with_timezone(&chrono::Utc)),
                item_count: Some(row.last_item_count),
            });
        }
        Ok(out)
    }

    pub async fn discover_shelf(
        &self,
        shelf: &str,
        page: u32,
    ) -> Result<Vec<DiscoverEntryView>, CoreError> {
        self.discover_shelf_for_user(None, shelf, page).await
    }

    pub async fn discover_shelf_for_user(
        &self,
        user_id: Option<UserId>,
        shelf: &str,
        page: u32,
    ) -> Result<Vec<DiscoverEntryView>, CoreError> {
        let shelf = shelf.trim().to_ascii_lowercase();
        let custom_list_id = shelf
            .strip_prefix("list:")
            .and_then(|rest| rest.parse::<i64>().ok())
            .filter(|&id| id > 0);
        if custom_list_id.is_none() && !ALLOWED_DISCOVER_SHELVES.contains(&shelf.as_str()) {
            return Err(CoreError::validation(
                "Invalid discover shelf name (expected one of: trending, digital, theaters, physical, upcoming, tv, watchlist, or list:<id>)",
                Some("shelf"),
            ));
        }

        let page = page.clamp(1, MAX_DISCOVER_PAGE);

        // User-scoped "watchlist" and custom "list:<id>" shelves are served directly from ReadDb,
        // never through the shared TMDB discover_cache or live external HTTP calls.
        let entries: Vec<TmdbDiscoverEntry> = if let Some(list_id) = custom_list_id {
            let page_size: u64 = 20;
            let offset = u64::from(page.saturating_sub(1)).saturating_mul(page_size);
            let list_exists = import_lists::Entity::find_by_id(list_id)
                .filter(import_lists::Column::Enabled.eq(true))
                .filter(import_lists::Column::ShowOnDiscover.eq(true))
                .one(self.db.read().conn())
                .await?
                .is_some();
            if !list_exists {
                return Ok(Vec::new());
            }
            let rows = import_list_items::Entity::find()
                .filter(import_list_items::Column::ImportListId.eq(list_id))
                .order_by_asc(import_list_items::Column::Rank)
                .order_by_asc(import_list_items::Column::Id)
                .offset(offset)
                .limit(page_size)
                .all(self.db.read().conn())
                .await?;
            rows.into_iter()
                .map(|row| {
                    let discover_mt = if row.media_type == "movie" {
                        "movies".to_string()
                    } else {
                        "tv".to_string()
                    };
                    TmdbDiscoverEntry {
                        tmdb_id: row.tmdb_id,
                        media_type: discover_mt,
                        title: row.title,
                        year: row.year,
                        release_date: None,
                        overview: row.overview,
                        poster_url: row.poster_url,
                        backdrop_url: None,
                        vote_average: row.vote_average,
                        popularity: 0.0,
                    }
                })
                .collect()
        } else if shelf == "watchlist" {
            let Some(uid) = user_id else {
                return Ok(Vec::new());
            };
            let page_size: usize = 20;
            let offset = (page as usize).saturating_sub(1).saturating_mul(page_size);
            let rows = user_watchlist_items::Entity::find()
                .filter(user_watchlist_items::Column::UserId.eq(uid.to_string()))
                .order_by_desc(user_watchlist_items::Column::AddedAt)
                .order_by_desc(user_watchlist_items::Column::Id)
                .all(self.db.read().conn())
                .await?;
            // Deduplicate (media_type, tmdb_id) across local + plex rows preserving added_at order.
            let mut seen: HashSet<(String, i32)> = HashSet::new();
            let mut deduped = Vec::new();
            for row in rows {
                let discover_mt = if row.media_type == "movie" {
                    "movies".to_string()
                } else {
                    "tv".to_string()
                };
                if seen.insert((discover_mt.clone(), row.tmdb_id)) {
                    deduped.push(TmdbDiscoverEntry {
                        tmdb_id: row.tmdb_id,
                        media_type: discover_mt,
                        title: row.title,
                        year: row.year,
                        release_date: None,
                        overview: None,
                        poster_url: row.poster_url,
                        backdrop_url: None,
                        vote_average: None,
                        popularity: 0.0,
                    });
                }
            }
            deduped.into_iter().skip(offset).take(page_size).collect()
        } else {
            let meta = self.settings.get_metadata().await?;
            let base_suffix = if meta.settings.tmdb_base_url.trim().is_empty() {
                String::new()
            } else {
                let trimmed = meta.settings.tmdb_base_url.trim();
                let capped: String = trimmed.chars().take(64).collect();
                format!(":{capped}")
            };
            let cache_key = format!(
                "tmdb:discover:{shelf}:p{page}:{}:{}:{}{base_suffix}",
                meta.settings.language, meta.settings.region, meta.settings.include_adult
            );

            // Keep GET /discover/shelves strictly read-only on the DB (no write_tx during GET);
            // cache TMDB discover shelves in the bounded instance-owned in-memory moka cache.
            if let Some(cached) = self.discover_cache.get(&cache_key).await {
                cached
            } else {
                let client = self.settings.tmdb_client().await?;
                let fetched = client
                    .fetch_discover_shelf(&shelf, page)
                    .await
                    .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))?;
                self.discover_cache
                    .insert(cache_key, fetched.clone())
                    .await;
                fetched
            }
        };

        if entries.is_empty() {
            return Ok(Vec::new());
        }

        let conn = self.db.read().conn();

        // Cross-reference against local catalog external IDs & available targets.
        let tmdb_ids_str: Vec<String> = entries
            .iter()
            .map(|e| e.tmdb_id.to_string())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let tmdb_ids_i32: Vec<i32> = entries
            .iter()
            .map(|e| e.tmdb_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let mut local_map: HashMap<(String, String), i64> = HashMap::new();
        let mut matched_item_ids: Vec<i64> = Vec::new();
        let ext_rows = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::Provider.is_in([
                ExternalIdProvider::TmdbMovie.as_str(),
                ExternalIdProvider::TmdbTv.as_str(),
            ]))
            .filter(media_external_ids::Column::ExternalId.is_in(tmdb_ids_str))
            .all(conn)
            .await?;
        for r in ext_rows {
            local_map.insert((r.provider, r.external_id), r.media_item_id);
            matched_item_ids.push(r.media_item_id);
        }
        matched_item_ids.sort_unstable();
        matched_item_ids.dedup();

        let mut available_profiles_by_item: HashMap<i64, BTreeSet<i64>> = HashMap::new();
        if !matched_item_ids.is_empty() {
            let targets = version_targets::Entity::find()
                .filter(version_targets::Column::MediaItemId.is_in(matched_item_ids))
                .all(conn)
                .await?;
            for vt in targets {
                if (vt.file_count > 0 || vt.available_episode_count > 0)
                    && let Some(pid) = vt.quality_profile_id
                {
                    available_profiles_by_item
                        .entry(vt.media_item_id)
                        .or_default()
                        .insert(pid);
                }
            }
        }

        // Cross-reference per-user watchlist membership and active request status.
        let mut watchlist_set: HashSet<(String, i32)> = HashSet::new();
        let mut request_status_map: HashMap<(String, i32), RequestStatus> = HashMap::new();
        if let Some(uid) = user_id {
            if shelf == "watchlist" {
                for e in &entries {
                    watchlist_set.insert((e.media_type.clone(), e.tmdb_id));
                }
            } else {
                let wl_rows = user_watchlist_items::Entity::find()
                    .filter(user_watchlist_items::Column::UserId.eq(uid.to_string()))
                    .filter(user_watchlist_items::Column::TmdbId.is_in(tmdb_ids_i32.clone()))
                    .all(conn)
                    .await?;
                for row in wl_rows {
                    let discover_mt = if row.media_type == "movie" {
                        "movies".to_string()
                    } else {
                        "tv".to_string()
                    };
                    watchlist_set.insert((discover_mt, row.tmdb_id));
                }
            }

            let req_rows = media_requests::Entity::find()
                .filter(media_requests::Column::UserId.eq(uid.to_string()))
                .filter(media_requests::Column::TmdbId.is_in(tmdb_ids_i32))
                .all(conn)
                .await?;
            for req in req_rows {
                let Ok(status) = RequestStatus::from_str(&req.status) else {
                    continue;
                };
                if !status.is_active() {
                    continue;
                }
                let discover_mt = if req.media_type == "movie" {
                    "movies".to_string()
                } else {
                    "tv".to_string()
                };
                let key = (discover_mt, req.tmdb_id);
                let replace = match request_status_map.get(&key) {
                    None => true,
                    Some(&existing) => request_status_rank(status) > request_status_rank(existing),
                };
                if replace {
                    request_status_map.insert(key, status);
                }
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
                    .copied();
                let available_profile_ids = mid
                    .and_then(|id| available_profiles_by_item.get(&id))
                    .map(|set| set.iter().copied().map(QualityProfileId::new).collect())
                    .unwrap_or_default();
                let in_watchlist = watchlist_set.contains(&(entry.media_type.clone(), entry.tmdb_id));
                let request_status = request_status_map
                    .get(&(entry.media_type.clone(), entry.tmdb_id))
                    .copied();
                DiscoverEntryView {
                    entry,
                    in_library: mid.is_some(),
                    media_item_id: mid.map(MediaItemId::new),
                    in_watchlist,
                    request_status,
                    available_profile_ids,
                }
            })
            .collect())
    }

    /// Fetch rich TMDB hero details (overview, backdrop, cast/crew, seasons, ratings) for a
    /// discover/unowned title and cross-reference against local library, user watchlist, and requests.
    pub async fn discover_detail_for_user(
        &self,
        user_id: Option<UserId>,
        media_type: &str,
        tmdb_id: i32,
    ) -> Result<DiscoverDetailView, CoreError> {
        if tmdb_id <= 0 {
            return Err(CoreError::validation(
                "tmdb_id must be a positive integer",
                Some("tmdb_id"),
            ));
        }

        let normalized_kind = match media_type.trim().to_ascii_lowercase().as_str() {
            "movie" | "movies" => "movie",
            "series" | "tv" | "anime" => "series",
            _ => {
                return Err(CoreError::validation(
                    "Invalid media_type (expected movie or series)",
                    Some("media_type"),
                ));
            }
        };

        let meta = self.settings.get_metadata().await?;
        let base_suffix = if meta.settings.tmdb_base_url.trim().is_empty() {
            String::new()
        } else {
            let trimmed = meta.settings.tmdb_base_url.trim();
            let capped: String = trimmed.chars().take(64).collect();
            format!(":{capped}")
        };
        let cache_key = format!(
            "tmdb:detail:{normalized_kind}:{tmdb_id}:{}:{}{base_suffix}",
            meta.settings.language, meta.settings.region
        );

        let mut detail = if let Some(cached) = self.discover_detail_cache.get(&cache_key).await {
            cached
        } else {
            let client = self.settings.tmdb_client().await?;
            let fetched = if normalized_kind == "movie" {
                let d = client
                    .movie_details(tmdb_id)
                    .await
                    .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))?;
                DiscoverDetailView {
                    tmdb_id: d.tmdb_id,
                    media_type: MediaType::Movie,
                    title: d.title,
                    original_title: d.original_title,
                    year: d.year,
                    overview: d.overview,
                    status: d.status,
                    poster_url: d.poster_url,
                    backdrop_url: d.backdrop_url,
                    runtime_mins: d.runtime_mins,
                    genres: d.genres,
                    content_rating: d.content_rating,
                    tmdb_rating: d.vote_average,
                    tmdb_votes: d.vote_count,
                    imdb_id: d.imdb_id,
                    tvdb_id: None,
                    original_language: d.original_language,
                    network_name: None,
                    in_cinemas_date: d.in_cinemas_date,
                    digital_release_date: d.digital_release_date,
                    physical_release_date: d.physical_release_date,
                    collection_tmdb_id: d.collection_tmdb_id,
                    collection_name: d.collection_name,
                    seasons: Vec::new(),
                    credits: d
                        .credits
                        .into_iter()
                        .map(|c| DiscoverCreditView {
                            tmdb_person_id: c.tmdb_id,
                            name: c.name,
                            profile_url: c.profile_url,
                            credit_type: c.credit_type,
                            department: c.department,
                            job: c.job,
                            character_name: c.character_name,
                            billing_order: c.billing_order,
                        })
                        .collect(),
                    in_library: false,
                    media_item_id: None,
                    in_watchlist: false,
                    request_status: None,
                    available_profile_ids: Vec::new(),
                }
            } else {
                let d = client
                    .tv_details(tmdb_id)
                    .await
                    .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))?;
                DiscoverDetailView {
                    tmdb_id: d.tmdb_id,
                    media_type: MediaType::Series,
                    title: d.title,
                    original_title: d.original_name,
                    year: d.year,
                    overview: d.overview,
                    status: d.status,
                    poster_url: d.poster_url,
                    backdrop_url: d.backdrop_url,
                    runtime_mins: d.runtime_mins,
                    genres: d.genres,
                    content_rating: d.content_rating,
                    tmdb_rating: d.vote_average,
                    tmdb_votes: d.vote_count,
                    imdb_id: d.imdb_id,
                    tvdb_id: d.tvdb_id,
                    original_language: d.original_language,
                    network_name: d.network_name,
                    in_cinemas_date: None,
                    digital_release_date: None,
                    physical_release_date: None,
                    collection_tmdb_id: None,
                    collection_name: None,
                    seasons: d
                        .seasons
                        .into_iter()
                        .map(|s| DiscoverSeasonSummaryView {
                            season_number: s.season_number,
                            name: s.name,
                            overview: s.overview,
                            poster_url: s.poster_url,
                            air_date: s.air_date,
                        })
                        .collect(),
                    credits: d
                        .credits
                        .into_iter()
                        .map(|c| DiscoverCreditView {
                            tmdb_person_id: c.tmdb_id,
                            name: c.name,
                            profile_url: c.profile_url,
                            credit_type: c.credit_type,
                            department: c.department,
                            job: c.job,
                            character_name: c.character_name,
                            billing_order: c.billing_order,
                        })
                        .collect(),
                    in_library: false,
                    media_item_id: None,
                    in_watchlist: false,
                    request_status: None,
                    available_profile_ids: Vec::new(),
                }
            };
            self.discover_detail_cache
                .insert(cache_key, fetched.clone())
                .await;
            fetched
        };

        // Always cross-reference live local library, watchlist, and request status from ReadDb.
        let conn = self.db.read().conn();
        let provider = if normalized_kind == "movie" {
            ExternalIdProvider::TmdbMovie.as_str()
        } else {
            ExternalIdProvider::TmdbTv.as_str()
        };
        let ext_row = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::Provider.eq(provider))
            .filter(media_external_ids::Column::ExternalId.eq(tmdb_id.to_string()))
            .one(conn)
            .await?;

        if let Some(ext) = ext_row {
            detail.in_library = true;
            detail.media_item_id = Some(MediaItemId::new(ext.media_item_id));
            let targets = version_targets::Entity::find()
                .filter(version_targets::Column::MediaItemId.eq(ext.media_item_id))
                .all(conn)
                .await?;
            let mut avail_profiles: BTreeSet<i64> = BTreeSet::new();
            for vt in targets {
                if (vt.file_count > 0 || vt.available_episode_count > 0)
                    && let Some(pid) = vt.quality_profile_id
                {
                    avail_profiles.insert(pid);
                }
            }
            detail.available_profile_ids = avail_profiles
                .into_iter()
                .map(QualityProfileId::new)
                .collect();
        }

        if let Some(uid) = user_id {
            let wl_types: &[&str] = if normalized_kind == "movie" {
                &["movie"]
            } else {
                &["series", "anime"]
            };
            let wl_row = user_watchlist_items::Entity::find()
                .filter(user_watchlist_items::Column::UserId.eq(uid.to_string()))
                .filter(user_watchlist_items::Column::TmdbId.eq(tmdb_id))
                .filter(user_watchlist_items::Column::MediaType.is_in(wl_types.iter().copied()))
                .one(conn)
                .await?;
            detail.in_watchlist = wl_row.is_some();

            let req_rows = media_requests::Entity::find()
                .filter(media_requests::Column::UserId.eq(uid.to_string()))
                .filter(media_requests::Column::TmdbId.eq(tmdb_id))
                .filter(media_requests::Column::MediaType.is_in(wl_types.iter().copied()))
                .all(conn)
                .await?;
            let mut best_status: Option<RequestStatus> = None;
            for req in req_rows {
                let Ok(status) = RequestStatus::from_str(&req.status) else {
                    continue;
                };
                if !status.is_active() {
                    continue;
                }
                let replace = match best_status {
                    None => true,
                    Some(existing) => request_status_rank(status) > request_status_rank(existing),
                };
                if replace {
                    best_status = Some(status);
                }
            }
            detail.request_status = best_status;
        }

        Ok(detail)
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
        let mut seen_imdb: HashSet<String> = HashSet::new();
        let conn = self.db.read().conn();

        // 1. Check local catalog first (indexed SQL lookups, never full-table scans)
        let mut local_ids: BTreeSet<i64> = BTreeSet::new();
        if let Some(tid) = tmdb_id {
            let rows = media_external_ids::Entity::find()
                .filter(
                    media_external_ids::Column::Provider
                        .eq(ExternalIdProvider::TmdbMovie.as_str()),
                )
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
                .filter(media_items::Column::Id.is_in(local_ids.into_iter().collect::<Vec<_>>()))
                .filter(media_items::Column::MediaType.eq(MediaType::Movie.as_str()))
                .order_by_asc(media_items::Column::SortTitle)
                .order_by_asc(media_items::Column::Id)
                .all(conn)
                .await?
        } else if let Some(q) = term.map(str::trim).filter(|s| !s.is_empty()) {
            search_local_media_items(conn, &[MediaType::Movie.as_str()], q).await?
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
                if let Some(ref i) = imdb {
                    seen_imdb.insert(i.trim().to_ascii_lowercase());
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

        // 2. Optionally enrich from TMDB if API key is configured (respects custom tmdb_base_url)
        if let Ok(client) = self.settings.tmdb_client().await {
            let mut resolved_remote = false;
            if let Some(tid) = tmdb_id {
                if seen_tmdb.contains(&tid) {
                    resolved_remote = true;
                } else {
                    match client.movie_details(tid).await {
                        Ok(details) => {
                            resolved_remote = true;
                            let imdb_dup = details.imdb_id.as_deref().is_some_and(|i| {
                                seen_imdb.contains(&i.trim().to_ascii_lowercase())
                            });
                            if !imdb_dup && seen_tmdb.insert(details.tmdb_id) {
                                if let Some(ref i) = details.imdb_id {
                                    seen_imdb.insert(i.trim().to_ascii_lowercase());
                                }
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
                        }
                        Err(err) => {
                            tracing::warn!(
                                tmdb_id = tid,
                                error = %redact_urls_in_text(&err.to_string()),
                                "TMDB movie_details lookup failed"
                            );
                        }
                    }
                }
            }
            if !resolved_remote
                && let Some(imdb) = imdb_id.map(str::trim).filter(|s| !s.is_empty())
            {
                let norm_imdb = imdb.to_ascii_lowercase();
                if seen_imdb.contains(&norm_imdb) {
                    resolved_remote = true;
                } else {
                    match client.find_movie_by_imdb_id(imdb).await {
                        Ok(Some(hit)) => {
                            resolved_remote = true;
                            if seen_tmdb.insert(hit.tmdb_id) && seen_imdb.insert(norm_imdb) {
                                results.push(LookupResultView {
                                    media_type: MediaType::Movie,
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
                        }
                        Ok(None) => {}
                        Err(err) => {
                            tracing::warn!(
                                imdb_id = imdb,
                                error = %redact_urls_in_text(&err.to_string()),
                                "TMDB find_movie_by_imdb_id lookup failed"
                            );
                        }
                    }
                }
            }
            if !resolved_remote
                && let Some(q) = term.map(str::trim).filter(|s| !s.is_empty())
            {
                match client.search_movie(q, None).await {
                    Ok(hits) => {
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
                    Err(err) => {
                        tracing::warn!(
                            term = q,
                            error = %redact_urls_in_text(&err.to_string()),
                            "TMDB search_movie lookup failed"
                        );
                    }
                }
            }
        }

        populate_local_ids_by_tmdb(conn, ExternalIdProvider::TmdbMovie, &mut results).await?;

        Ok(results)
    }

    /// Lookup series/anime by search term, TVDB ID, TMDB ID, or IMDb ID
    /// (checks local catalog and optionally TMDB).
    pub async fn lookup_series(
        &self,
        term: Option<&str>,
        tvdb_id: Option<i32>,
        tmdb_id: Option<i32>,
        imdb_id: Option<&str>,
    ) -> Result<Vec<LookupResultView>, CoreError> {
        let mut results: Vec<LookupResultView> = Vec::new();
        let mut seen_tmdb: HashSet<i32> = HashSet::new();
        let mut seen_tvdb: HashSet<i32> = HashSet::new();
        let mut seen_imdb: HashSet<String> = HashSet::new();
        let conn = self.db.read().conn();

        let mut local_ids: BTreeSet<i64> = BTreeSet::new();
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
                .filter(
                    media_external_ids::Column::Provider.eq(ExternalIdProvider::TmdbTv.as_str()),
                )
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

        let series_types = [MediaType::Series.as_str(), MediaType::Anime.as_str()];
        let local_items = if !local_ids.is_empty() {
            media_items::Entity::find()
                .filter(media_items::Column::Id.is_in(local_ids.into_iter().collect::<Vec<_>>()))
                .filter(media_items::Column::MediaType.is_in(series_types))
                .order_by_asc(media_items::Column::SortTitle)
                .order_by_asc(media_items::Column::Id)
                .all(conn)
                .await?
        } else if let Some(q) = term.map(str::trim).filter(|s| !s.is_empty()) {
            search_local_media_items(conn, &series_types, q).await?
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
                if let Some(tv) = tvdb {
                    seen_tvdb.insert(tv);
                }
                if let Some(ref i) = imdb {
                    seen_imdb.insert(i.trim().to_ascii_lowercase());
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

        if let Ok(client) = self.settings.tmdb_client().await {
            let mut resolved_remote = false;
            if let Some(tvdb) = tvdb_id {
                if seen_tvdb.contains(&tvdb) {
                    resolved_remote = true;
                } else {
                    match client.find_tv_by_tvdb_id(tvdb).await {
                        Ok(Some(hit)) => {
                            resolved_remote = true;
                            if seen_tmdb.insert(hit.tmdb_id) && seen_tvdb.insert(tvdb) {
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
                        }
                        Ok(None) => {
                            // Fall through to imdb_id / tmdb_id / term when TVDB ID is absent on TMDB.
                        }
                        Err(err) => {
                            tracing::warn!(
                                tvdb_id = tvdb,
                                error = %redact_urls_in_text(&err.to_string()),
                                "TMDB find_tv_by_tvdb_id lookup failed"
                            );
                        }
                    }
                }
            }
            if !resolved_remote
                && let Some(imdb) = imdb_id.map(str::trim).filter(|s| !s.is_empty())
            {
                let norm_imdb = imdb.to_ascii_lowercase();
                if seen_imdb.contains(&norm_imdb) {
                    resolved_remote = true;
                } else {
                    match client.find_tv_by_imdb_id(imdb).await {
                        Ok(Some(hit)) => {
                            resolved_remote = true;
                            if seen_tmdb.insert(hit.tmdb_id) && seen_imdb.insert(norm_imdb) {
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
                        }
                        Ok(None) => {}
                        Err(err) => {
                            tracing::warn!(
                                imdb_id = imdb,
                                error = %redact_urls_in_text(&err.to_string()),
                                "TMDB find_tv_by_imdb_id lookup failed"
                            );
                        }
                    }
                }
            }
            if !resolved_remote
                && let Some(tid) = tmdb_id
            {
                if seen_tmdb.contains(&tid) {
                    resolved_remote = true;
                } else {
                    match client.tv_details(tid).await {
                        Ok(details) => {
                            resolved_remote = true;
                            let tvdb_dup =
                                details.tvdb_id.is_some_and(|v| seen_tvdb.contains(&v));
                            let imdb_dup = details.imdb_id.as_deref().is_some_and(|i| {
                                seen_imdb.contains(&i.trim().to_ascii_lowercase())
                            });
                            if !tvdb_dup && !imdb_dup && seen_tmdb.insert(details.tmdb_id) {
                                if let Some(v) = details.tvdb_id {
                                    seen_tvdb.insert(v);
                                }
                                if let Some(ref i) = details.imdb_id {
                                    seen_imdb.insert(i.trim().to_ascii_lowercase());
                                }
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
                        }
                        Err(err) => {
                            tracing::warn!(
                                tmdb_id = tid,
                                error = %redact_urls_in_text(&err.to_string()),
                                "TMDB tv_details lookup failed"
                            );
                        }
                    }
                }
            }
            if !resolved_remote
                && let Some(q) = term.map(str::trim).filter(|s| !s.is_empty())
            {
                match client.search_tv(q, None).await {
                    Ok(hits) => {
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
                    Err(err) => {
                        tracing::warn!(
                            term = q,
                            error = %redact_urls_in_text(&err.to_string()),
                            "TMDB search_tv lookup failed"
                        );
                    }
                }
            }
        }

        populate_local_ids_by_tmdb(conn, ExternalIdProvider::TmdbTv, &mut results).await?;

        Ok(results)
    }
}

async fn populate_local_ids_by_tmdb(
    conn: &sea_orm::DatabaseConnection,
    provider: ExternalIdProvider,
    results: &mut [LookupResultView],
) -> Result<(), CoreError> {
    let unresolved_tmdb_ids: Vec<String> = results
        .iter()
        .filter(|r| r.local_media_item_id.is_none())
        .filter_map(|r| r.tmdb_id.filter(|&id| id > 0).map(|id| id.to_string()))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if unresolved_tmdb_ids.is_empty() {
        return Ok(());
    }
    let ext_rows = media_external_ids::Entity::find()
        .filter(media_external_ids::Column::Provider.eq(provider.as_str()))
        .filter(media_external_ids::Column::ExternalId.is_in(unresolved_tmdb_ids))
        .all(conn)
        .await?;
    let local_by_tmdb: HashMap<i32, MediaItemId> = ext_rows
        .into_iter()
        .filter_map(|r| {
            r.external_id
                .parse::<i32>()
                .ok()
                .map(|tid| (tid, MediaItemId::new(r.media_item_id)))
        })
        .collect();
    for res in results {
        if res.local_media_item_id.is_none()
            && let Some(tid) = res.tmdb_id
            && let Some(&mid) = local_by_tmdb.get(&tid)
        {
            res.local_media_item_id = Some(mid);
        }
    }
    Ok(())
}

async fn search_local_media_items(
    conn: &sea_orm::DatabaseConnection,
    media_types: &[&str],
    term: &str,
) -> Result<Vec<media_items::Model>, CoreError> {
    let alias_subquery = Query::select()
        .column(media_aliases::Column::MediaItemId)
        .from(media_aliases::Entity)
        .and_where(sql_flexible_text_match(
            Expr::col(media_aliases::Column::NormalizedAlias),
            term,
        ))
        .to_owned();

    let rows = media_items::Entity::find()
        .filter(media_items::Column::MediaType.is_in(media_types.iter().copied()))
        .filter(
            Condition::any()
                .add(sql_flexible_text_match(
                    Expr::col(media_items::Column::Title),
                    term,
                ))
                .add(sql_flexible_text_match(
                    Expr::col(media_items::Column::SortTitle),
                    term,
                ))
                .add(media_items::Column::Id.in_subquery(alias_subquery)),
        )
        .order_by_asc(media_items::Column::SortTitle)
        .order_by_asc(media_items::Column::Id)
        .limit(LOCAL_LOOKUP_LIMIT)
        .all(conn)
        .await?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use marquee_db::DbPools;
    use marquee_domain::{EpisodeOrdering, ExternalIdProvider, MediaType, SeriesType};
    use marquee_integrations::http::HttpClientFactory;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::catalog::{CatalogService, UpsertMovieInput, UpsertSeriesInput};
    use crate::config_store::ConfigStore;
    use crate::crypto::SecretKey;
    use crate::events::EventBus;
    use crate::settings::{MetadataSettings, SettingsService, UpdateMetadataSettingsInput};

    #[tokio::test]
    async fn lookup_falls_through_on_tvdb_none_and_deduplicates_by_tvdb_and_imdb() {
        let server = MockServer::start().await;

        // TVDB 99999 returns empty tv_results -> should fall through to term search!
        Mock::given(method("GET"))
            .and(path("/find/99999"))
            .and(query_param("external_source", "tvdb_id"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "movie_results": [],
                "tv_results": []
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/search/tv"))
            .and(query_param("query", "Fallback Show"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [{
                    "id": 4444,
                    "name": "Fallback Show",
                    "first_air_date": "2024-01-01"
                }]
            })))
            .mount(&server)
            .await;

        // Local TVDB-only show (tvdb=12345, no tmdb_id): TMDB must NOT return a duplicate
        Mock::given(method("GET"))
            .and(path("/find/12345"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "movie_results": [],
                "tv_results": [{
                    "id": 7777,
                    "name": "Local Tvdb Show",
                    "first_air_date": "2022-05-01"
                }]
            })))
            .mount(&server)
            .await;

        // Local IMDb-only movie (imdb=tt1111111, no tmdb_id): TMDB must NOT return a duplicate
        Mock::given(method("GET"))
            .and(path("/find/tt1111111"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "movie_results": [{
                    "id": 8888,
                    "title": "Local Imdb Movie",
                    "release_date": "2021-03-01"
                }],
                "tv_results": []
            })))
            .mount(&server)
            .await;

        let db = DbPools::connect_and_migrate("sqlite::memory:").await.unwrap();
        let key = Arc::new(SecretKey::ephemeral_for_tests());
        let config = ConfigStore::new(db.clone(), key);
        let http = HttpClientFactory::new_default();
        let settings = SettingsService::new(config, http.clone());
        settings
            .update_metadata(UpdateMetadataSettingsInput {
                settings: MetadataSettings {
                    tmdb_base_url: server.uri(),
                    ..Default::default()
                },
                tmdb_api_key: Some("test-key".to_string()),
                tvdb_api_key: None,
                tvdb_pin: None,
                mdblist_api_key: None,
            })
            .await
            .unwrap();

        let catalog = CatalogService::new(db.clone(), EventBus::new());
        let local_show = catalog
            .upsert_series(UpsertSeriesInput {
                media_type: MediaType::Series,
                title: "Local Tvdb Show".to_string(),
                year: Some(2022),
                overview: None,
                status: Some("continuing".to_string()),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: None,
                content_rating: None,
                original_language: None,
                series_type: SeriesType::Standard,
                broadcast_type: None,
                network_name: None,
                episode_ordering: EpisodeOrdering::TmdbAired,
                tmdb_episode_group_id: None,
                external_ids: vec![(ExternalIdProvider::Tvdb, "12345".to_string())],
                aliases: Vec::new(),
                genres: Vec::new(),
                synced_now: false,
            })
            .await
            .unwrap();
        let local_movie = catalog
            .upsert_movie(UpsertMovieInput {
                title: "Local Imdb Movie".to_string(),
                year: Some(2021),
                overview: None,
                status: Some("released".to_string()),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: None,
                content_rating: None,
                original_language: None,
                collection_id: None,
                in_cinemas_date: None,
                digital_release_date: None,
                physical_release_date: None,
                external_ids: vec![(ExternalIdProvider::Imdb, "tt1111111".to_string())],
                aliases: Vec::new(),
                genres: Vec::new(),
                synced_now: false,
            })
            .await
            .unwrap();

        let rm = ReadModelService::new(db, settings, http);

        // 1. Fall through from Ok(None) on find_tv_by_tvdb_id to term search
        let fell_through = rm
            .lookup_series(Some("Fallback Show"), Some(99999), None, None)
            .await
            .unwrap();
        assert_eq!(fell_through.len(), 1);
        assert_eq!(fell_through[0].tmdb_id, Some(4444));

        // 2. Local TVDB-only series is NOT duplicated with a remote TMDB entry
        let tvdb_dedup = rm
            .lookup_series(None, Some(12345), None, None)
            .await
            .unwrap();
        assert_eq!(tvdb_dedup.len(), 1);
        assert_eq!(tvdb_dedup[0].local_media_item_id, Some(local_show.id));

        // 3. Local IMDb-only movie is NOT duplicated with a remote TMDB entry
        let imdb_dedup = rm
            .lookup_movies(None, None, Some("tt1111111"))
            .await
            .unwrap();
        assert_eq!(imdb_dedup.len(), 1);
        assert_eq!(imdb_dedup[0].local_media_item_id, Some(local_movie.id));
    }
}
