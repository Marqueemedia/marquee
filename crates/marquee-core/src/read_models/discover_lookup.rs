use std::collections::{BTreeSet, HashMap, HashSet};
use std::str::FromStr;

use marquee_db::entities::{media_aliases, media_external_ids, media_items};
use marquee_domain::{ExternalIdProvider, MediaItemId, MediaType};
use marquee_integrations::http::redact_urls_in_text;
use marquee_integrations::metadata::TmdbDiscoverEntry;
use sea_orm::sea_query::{Expr, Func, LikeExpr, Query};
use sea_orm::{
    ColumnTrait, Condition, EntityTrait, QueryFilter, QueryOrder, QuerySelect,
};

use super::ReadModelService;
use super::browse::escape_like_contains;
use super::types::{DiscoverEntryView, LookupResultView};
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
];

impl ReadModelService {
    pub async fn discover_shelf(
        &self,
        shelf: &str,
        page: u32,
    ) -> Result<Vec<DiscoverEntryView>, CoreError> {
        let shelf = shelf.trim().to_ascii_lowercase();
        if !ALLOWED_DISCOVER_SHELVES.contains(&shelf.as_str()) {
            return Err(CoreError::validation(
                "Invalid discover shelf name (expected one of: trending, digital, theaters, physical, upcoming, tv)",
                Some("shelf"),
            ));
        }

        let page = page.clamp(1, MAX_DISCOVER_PAGE);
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
        let entries: Vec<TmdbDiscoverEntry> =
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
            } else if let Some(imdb) = imdb_id.map(str::trim).filter(|s| !s.is_empty()) {
                if let Ok(Some(hit)) = client.find_movie_by_imdb_id(imdb).await
                    && seen_tmdb.insert(hit.tmdb_id)
                {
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

        Ok(results)
    }
}

async fn search_local_media_items(
    conn: &sea_orm::DatabaseConnection,
    media_types: &[&str],
    term: &str,
) -> Result<Vec<media_items::Model>, CoreError> {
    use sea_orm::sea_query::ExprTrait as _;
    let pattern = escape_like_contains(&term.to_lowercase());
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

    let rows = media_items::Entity::find()
        .filter(media_items::Column::MediaType.is_in(media_types.iter().copied()))
        .filter(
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
        )
        .order_by_asc(media_items::Column::SortTitle)
        .order_by_asc(media_items::Column::Id)
        .limit(LOCAL_LOOKUP_LIMIT)
        .all(conn)
        .await?;
    Ok(rows)
}
