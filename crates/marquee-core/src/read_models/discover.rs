//! Read-only Discover shelves, import-list shelves, and Discover detail projections.
//!
//! Owns `list_discover_shelves_catalog_for_actor`, `list_discover_shelves_catalog`,
//! `discover_shelf`, `discover_shelf_for_actor`, and `discover_detail_for_user`.
//! Does *not* own catalog search lookup (`super::lookup`) or DB writes.
//! Invariants: global catalog returns only `shared_with_users = true`; unscoped `discover_shelf`
//! rejects user-scoped `"watchlist"` and `"list:<id>"` shelves; `IN` queries chunk at 500.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::str::FromStr;

use marquee_db::entities::{
    import_list_items, import_lists, media_external_ids, media_requests,
    user_import_list_preferences, user_watchlist_items, version_targets,
};
use marquee_domain::{
    ExternalIdProvider, ImportListId, MediaItemId, MediaType, QualityProfileId, RequestStatus,
    UserId,
};
use marquee_integrations::http::redact_urls_in_text;
use marquee_integrations::metadata::TmdbDiscoverEntry;
use sea_orm::sea_query::{Expr, Func, Order};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect};

use super::types::{
    DiscoverCreditView, DiscoverDetailView, DiscoverEntryView, DiscoverSeasonSummaryView,
    DiscoverShelfCatalogEntry,
};
use super::{IN_CHUNK_SIZE, ReadModelService, tmdb_cache_key_prefix};
use crate::auth::AuthPrincipal;
use crate::error::CoreError;

const MAX_DISCOVER_PAGE: u32 = 100;
const ALLOWED_DISCOVER_SHELVES: &[&str] = &[
    "trending",
    "digital",
    "theaters",
    "physical",
    "upcoming",
    "tv",
    "watchlist",
];

fn builtin_discover_shelves() -> Vec<DiscoverShelfCatalogEntry> {
    vec![
        ("watchlist", "Your Watchlist"),
        ("trending", "Trending"),
        ("digital", "Digital / Streaming"),
        ("theaters", "In Theaters"),
        ("physical", "4K Blu-ray / Physical"),
        ("upcoming", "Upcoming"),
        ("tv", "New TV"),
    ]
    .into_iter()
    .map(|(id, label)| DiscoverShelfCatalogEntry {
        id: id.to_string(),
        label: label.to_string(),
        builtin: true,
        provider: None,
        import_list_id: None,
        owner_scope: None,
        last_synced_at: None,
        item_count: None,
    })
    .collect()
}

fn request_status_rank(status: RequestStatus) -> u8 {
    match status {
        RequestStatus::Available => 5,
        RequestStatus::PartiallyAvailable => 4,
        RequestStatus::Processing => 3,
        RequestStatus::Approved => 2,
        RequestStatus::Pending => 1,
        RequestStatus::Failed
        | RequestStatus::Declined
        | RequestStatus::Cancelled
        | RequestStatus::Archived => 0,
    }
}

impl ReadModelService {
    /// Returns all built-in Discover shelves plus enabled Import Lists visible to `actor`
    /// (global shared lists, admin-only global lists for effective Admins, and `actor`'s own
    /// personal lists) excluding any list hidden in `user_import_list_preferences`.
    /// Reads exclusively from `ReadDb` (zero network calls).
    pub async fn list_discover_shelves_catalog_for_actor(
        &self,
        actor: &AuthPrincipal,
    ) -> Result<Vec<DiscoverShelfCatalogEntry>, CoreError> {
        let mut out = builtin_discover_shelves();
        let conn = self.db.read().conn();
        let uid = actor.user_id.to_string();
        let is_admin = actor.is_effective_admin();

        let hidden_ids: HashSet<i64> = user_import_list_preferences::Entity::find()
            .filter(user_import_list_preferences::Column::UserId.eq(&uid))
            .filter(user_import_list_preferences::Column::Hidden.eq(true))
            .all(conn)
            .await?
            .into_iter()
            .map(|p| p.import_list_id)
            .collect();

        let custom_rows = import_lists::Entity::find()
            .filter(import_lists::Column::Enabled.eq(true))
            .filter(import_lists::Column::ShowOnDiscover.eq(true))
            .order_by_asc(import_lists::Column::DiscoverSortOrder)
            .order_by_asc(import_lists::Column::Name)
            .all(conn)
            .await?;

        for row in custom_rows {
            if hidden_ids.contains(&row.id) {
                continue;
            }
            let owner_scope = match row.owner_user_id.as_deref() {
                None if row.shared_with_users || is_admin => "global",
                Some(owner) if owner == uid => "personal",
                _ => continue,
            };
            out.push(DiscoverShelfCatalogEntry {
                id: format!("list:{}", row.id),
                label: row.name,
                builtin: false,
                provider: Some(row.provider),
                import_list_id: Some(ImportListId::new(row.id)),
                owner_scope: Some(owner_scope.to_string()),
                last_synced_at: row.last_synced_at.map(|t| t.with_timezone(&chrono::Utc)),
                item_count: Some(row.last_item_count),
            });
        }
        Ok(out)
    }

    /// Returns all built-in Discover shelves plus enabled shared global Import Lists marked
    /// `show_on_discover`. Reads exclusively from `ReadDb` (zero network calls).
    pub async fn list_discover_shelves_catalog(
        &self,
    ) -> Result<Vec<DiscoverShelfCatalogEntry>, CoreError> {
        let mut out = builtin_discover_shelves();

        let custom_rows = import_lists::Entity::find()
            .filter(import_lists::Column::Enabled.eq(true))
            .filter(import_lists::Column::ShowOnDiscover.eq(true))
            .filter(import_lists::Column::OwnerUserId.is_null())
            .filter(import_lists::Column::SharedWithUsers.eq(true))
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
                owner_scope: Some("global".to_string()),
                last_synced_at: row.last_synced_at.map(|t| t.with_timezone(&chrono::Utc)),
                item_count: Some(row.last_item_count),
            });
        }
        Ok(out)
    }

    /// Fetches a built-in global Discover shelf (rejecting user-scoped `watchlist` and `list:<id>`
    /// shelves, which must go through [`Self::discover_shelf_for_actor`]).
    pub async fn discover_shelf(
        &self,
        shelf: &str,
        page: u32,
    ) -> Result<Vec<DiscoverEntryView>, CoreError> {
        let norm = shelf.trim().to_ascii_lowercase();
        if norm == "watchlist" || norm.starts_with("list:") {
            return Err(CoreError::Forbidden(
                "User-scoped and import-list Discover shelves require actor authorization"
                    .to_string(),
            ));
        }
        self.discover_shelf_inner(None, &norm, page, None).await
    }

    /// Fetches a Discover shelf enforcing multi-user Import List visibility and per-user hide
    /// preferences for `list:<id>` shelves (returning `NotFound` when caller cannot view a list).
    pub async fn discover_shelf_for_actor(
        &self,
        actor: &AuthPrincipal,
        shelf: &str,
        page: u32,
    ) -> Result<Vec<DiscoverEntryView>, CoreError> {
        let shelf_norm = shelf.trim().to_ascii_lowercase();
        let preloaded_list = if let Some(list_id) = shelf_norm
            .strip_prefix("list:")
            .and_then(|rest| rest.parse::<i64>().ok())
            .filter(|&id| id > 0)
        {
            let conn = self.db.read().conn();
            let uid = actor.user_id.to_string();
            let Some(row) = import_lists::Entity::find_by_id(list_id)
                .filter(import_lists::Column::Enabled.eq(true))
                .filter(import_lists::Column::ShowOnDiscover.eq(true))
                .one(conn)
                .await?
            else {
                return Err(CoreError::NotFound("Discover shelf not found".to_string()));
            };
            let visible = match row.owner_user_id.as_deref() {
                None => row.shared_with_users || actor.is_effective_admin(),
                Some(owner) => owner == uid,
            };
            if !visible {
                return Err(CoreError::NotFound("Discover shelf not found".to_string()));
            }
            let hidden = user_import_list_preferences::Entity::find_by_id((uid, list_id))
                .one(conn)
                .await?
                .is_some_and(|p| p.hidden);
            if hidden {
                return Err(CoreError::NotFound("Discover shelf not found".to_string()));
            }
            Some(row)
        } else {
            None
        };
        self.discover_shelf_inner(Some(actor.user_id), &shelf_norm, page, preloaded_list)
            .await
    }

    async fn discover_shelf_inner(
        &self,
        user_id: Option<UserId>,
        shelf: &str,
        page: u32,
        preloaded_list: Option<import_lists::Model>,
    ) -> Result<Vec<DiscoverEntryView>, CoreError> {
        let custom_list_id = shelf
            .strip_prefix("list:")
            .and_then(|rest| rest.parse::<i64>().ok())
            .filter(|&id| id > 0);
        if custom_list_id.is_none() && !ALLOWED_DISCOVER_SHELVES.contains(&shelf) {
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
            if preloaded_list.is_none() {
                return Err(CoreError::Forbidden(
                    "Import-list Discover shelf requires actor authorization".to_string(),
                ));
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
            let page_size: u64 = 20;
            let offset = u64::from(page.saturating_sub(1)).saturating_mul(page_size);
            let conn = self.db.read().conn();
            let max_added = Func::max(Expr::col(user_watchlist_items::Column::AddedAt));
            let max_id = Func::max(Expr::col(user_watchlist_items::Column::Id));
            let grouped: Vec<(String, i32, i64)> = user_watchlist_items::Entity::find()
                .select_only()
                .column(user_watchlist_items::Column::MediaType)
                .column(user_watchlist_items::Column::TmdbId)
                .expr_as(max_id.clone(), "latest_id")
                .filter(user_watchlist_items::Column::UserId.eq(uid.to_string()))
                .group_by(user_watchlist_items::Column::MediaType)
                .group_by(user_watchlist_items::Column::TmdbId)
                .order_by(sea_orm::sea_query::SimpleExpr::from(max_added), Order::Desc)
                .order_by(sea_orm::sea_query::SimpleExpr::from(max_id), Order::Desc)
                .offset(offset)
                .limit(page_size)
                .into_tuple::<(String, i32, i64)>()
                .all(conn)
                .await?;
            if grouped.is_empty() {
                Vec::new()
            } else {
                let latest_ids: Vec<i64> = grouped.iter().map(|(_, _, id)| *id).collect();
                let mut rows_by_id: HashMap<i64, user_watchlist_items::Model> =
                    user_watchlist_items::Entity::find()
                        .filter(user_watchlist_items::Column::Id.is_in(latest_ids.clone()))
                        .all(conn)
                        .await?
                        .into_iter()
                        .map(|r| (r.id, r))
                        .collect();
                latest_ids
                    .into_iter()
                    .filter_map(|id| rows_by_id.remove(&id))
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
                            overview: None,
                            poster_url: row.poster_url,
                            backdrop_url: None,
                            vote_average: None,
                            popularity: 0.0,
                        }
                    })
                    .collect()
            }
        } else {
            let meta = self.settings.get_metadata().await?;
            let prefix =
                tmdb_cache_key_prefix(&meta.tmdb_mode, Some(&meta.settings.tmdb_base_url));
            let cache_key = format!(
                "tmdb:discover:{prefix}:{shelf}:p{page}:{}:{}:{}",
                meta.settings.language, meta.settings.region, meta.settings.include_adult
            );

            // Keep GET /discover/shelves strictly read-only on the DB (no write_tx during GET);
            // cache TMDB discover shelves in the bounded instance-owned in-memory moka cache.
            if let Some(cached) = self.discover_cache.get(&cache_key).await {
                cached
            } else {
                let client = self.settings.tmdb_client().await?;
                let fetched = client
                    .fetch_discover_shelf(shelf, page)
                    .await
                    .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))?;
                self.discover_cache
                    .insert(cache_key, fetched.clone())
                    .await;
                fetched
            }
        };

        self.enrich_discover_entries_for_user(user_id, entries, shelf == "watchlist")
            .await
    }

    /// Cross-references `TmdbDiscoverEntry` items against local library targets, per-user
    /// watchlist membership, and active request status using `ReadDb` only.
    pub(super) async fn enrich_discover_entries_for_user(
        &self,
        user_id: Option<UserId>,
        entries: Vec<TmdbDiscoverEntry>,
        assume_in_watchlist: bool,
    ) -> Result<Vec<DiscoverEntryView>, CoreError> {
        if entries.is_empty() {
            return Ok(Vec::new());
        }

        let conn = self.db.read().conn();

        // Cross-reference against local catalog external IDs & available targets.
        let tmdb_ids_str: Vec<String> = entries
            .iter()
            .filter(|e| e.tmdb_id > 0)
            .map(|e| e.tmdb_id.to_string())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let tmdb_ids_i32: Vec<i32> = entries
            .iter()
            .filter(|e| e.tmdb_id > 0)
            .map(|e| e.tmdb_id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let mut local_map: HashMap<(String, String), i64> = HashMap::new();
        let mut matched_item_ids: Vec<i64> = Vec::new();
        for chunk in tmdb_ids_str.chunks(IN_CHUNK_SIZE) {
            let ext_rows = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::Provider.is_in([
                    ExternalIdProvider::TmdbMovie.as_str(),
                    ExternalIdProvider::TmdbTv.as_str(),
                ]))
                .filter(media_external_ids::Column::ExternalId.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for r in ext_rows {
                local_map.insert((r.provider, r.external_id), r.media_item_id);
                matched_item_ids.push(r.media_item_id);
            }
        }
        matched_item_ids.sort_unstable();
        matched_item_ids.dedup();

        let mut available_profiles_by_item: HashMap<i64, BTreeSet<i64>> = HashMap::new();
        for chunk in matched_item_ids.chunks(IN_CHUNK_SIZE) {
            let targets = version_targets::Entity::find()
                .filter(version_targets::Column::MediaItemId.is_in(chunk.to_vec()))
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
            if assume_in_watchlist {
                for e in &entries {
                    watchlist_set.insert((e.media_type.clone(), e.tmdb_id));
                }
            } else {
                for chunk in tmdb_ids_i32.chunks(IN_CHUNK_SIZE) {
                    let wl_rows = user_watchlist_items::Entity::find()
                        .filter(user_watchlist_items::Column::UserId.eq(uid.to_string()))
                        .filter(user_watchlist_items::Column::TmdbId.is_in(chunk.to_vec()))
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
            }

            for chunk in tmdb_ids_i32.chunks(IN_CHUNK_SIZE) {
                let req_rows = media_requests::Entity::find()
                    .filter(media_requests::Column::UserId.eq(uid.to_string()))
                    .filter(media_requests::Column::TmdbId.is_in(chunk.to_vec()))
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
        let prefix =
            tmdb_cache_key_prefix(&meta.tmdb_mode, Some(&meta.settings.tmdb_base_url));
        let cache_key = format!(
            "tmdb:detail:{prefix}:{normalized_kind}:{tmdb_id}:{}:{}",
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

}
