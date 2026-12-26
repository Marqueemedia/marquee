//! Read-only local + external (TMDB) movie/series lookup and TV lookup enrichment.
//!
//! Owns `lookup_movies`, `lookup_series`, and `fetch_tv_lookup_enrichment` on
//! [`ReadModelService`], keeping raw `TmdbClient` details encapsulated inside `marquee-core`.
//! Discover shelves live in [`super::discover`].

use std::collections::{BTreeSet, HashMap, HashSet};
use std::str::FromStr;

use marquee_db::entities::{media_aliases, media_external_ids, media_items};
use marquee_domain::{ExternalIdProvider, MediaItemId, MediaType};
use marquee_integrations::http::redact_urls_in_text;
use sea_orm::sea_query::{Expr, Query};
use sea_orm::{ColumnTrait, Condition, EntityTrait, QueryFilter, QueryOrder, QuerySelect};

use super::ReadModelService;
use super::browse::sql_flexible_text_match;
use super::types::{LookupResultView, TvLookupEnrichment};
use crate::error::CoreError;

const LOCAL_LOOKUP_LIMIT: u64 = 25;

impl ReadModelService {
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

        // 2. TVDB-first remote lookup for Series/Anime when TVDB is available (relay or personal key).
        // Boxed so the combined async state machine stays small on 2 MiB debug stacks.
        let tvdb_resolved_any = Box::pin(self.lookup_series_tvdb(
            term,
            tvdb_id,
            tmdb_id,
            imdb_id,
            &mut results,
            &mut seen_tmdb,
            &mut seen_tvdb,
            &mut seen_imdb,
        ))
        .await;

        // 3. TMDB fallback when TVDB is unavailable or returned no matches.
        if !tvdb_resolved_any {
            Box::pin(self.lookup_series_tmdb(
                term,
                tvdb_id,
                tmdb_id,
                imdb_id,
                &mut results,
                &mut seen_tmdb,
                &mut seen_tvdb,
                &mut seen_imdb,
            ))
            .await;
        }

        populate_local_ids_by_external(conn, ExternalIdProvider::Tvdb, &mut results).await?;
        populate_local_ids_by_tmdb(conn, ExternalIdProvider::TmdbTv, &mut results).await?;

        Ok(results)
    }

    #[allow(clippy::too_many_arguments)]
    async fn lookup_series_tvdb(
        &self,
        term: Option<&str>,
        tvdb_id: Option<i32>,
        tmdb_id: Option<i32>,
        imdb_id: Option<&str>,
        results: &mut Vec<LookupResultView>,
        seen_tmdb: &mut HashSet<i32>,
        seen_tvdb: &mut HashSet<i32>,
        seen_imdb: &mut HashSet<String>,
    ) -> bool {
        let Ok(tvdb) = self.settings.tvdb_client().await else {
            return false;
        };
        let mut tvdb_resolved_any = false;
        let mut resolved_tvdb_remote = false;
        if let Some(tvdb_val) = tvdb_id {
            if seen_tvdb.contains(&tvdb_val) {
                resolved_tvdb_remote = true;
                tvdb_resolved_any = true;
            } else {
                match tvdb.series_extended(tvdb_val).await {
                    Ok(Some(ext)) => {
                        resolved_tvdb_remote = true;
                        tvdb_resolved_any = true;
                        let tmdb_dup = ext.tmdb_id.is_some_and(|v| seen_tmdb.contains(&v));
                        let imdb_dup = ext
                            .imdb_id
                            .as_deref()
                            .is_some_and(|i| seen_imdb.contains(&i.trim().to_ascii_lowercase()));
                        if !tmdb_dup && !imdb_dup && seen_tvdb.insert(ext.tvdb_id) {
                            if let Some(v) = ext.tmdb_id {
                                seen_tmdb.insert(v);
                            }
                            if let Some(ref i) = ext.imdb_id {
                                seen_imdb.insert(i.trim().to_ascii_lowercase());
                            }
                            results.push(LookupResultView {
                                media_type: MediaType::Series,
                                title: ext.name,
                                year: ext.year,
                                overview: ext.overview,
                                poster_url: ext.poster_url,
                                tmdb_id: ext.tmdb_id,
                                tvdb_id: Some(ext.tvdb_id),
                                imdb_id: ext.imdb_id,
                                local_media_item_id: None,
                            });
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        tracing::warn!(
                            tvdb_id = tvdb_val,
                            error = %redact_urls_in_text(&err.to_string()),
                            "TVDB series_extended lookup failed"
                        );
                    }
                }
            }
        }
        if !resolved_tvdb_remote
            && let Some(imdb) = imdb_id.map(str::trim).filter(|s| !s.is_empty())
        {
            let norm_imdb = imdb.to_ascii_lowercase();
            if seen_imdb.contains(&norm_imdb) {
                resolved_tvdb_remote = true;
                tvdb_resolved_any = true;
            } else {
                match tvdb.find_series_by_remote_id(imdb).await {
                    Ok(Some(hit)) => {
                        resolved_tvdb_remote = true;
                        tvdb_resolved_any = true;
                        if seen_tvdb.insert(hit.tvdb_id) && seen_imdb.insert(norm_imdb) {
                            if let Some(v) = hit.tmdb_id {
                                seen_tmdb.insert(v);
                            }
                            results.push(LookupResultView {
                                media_type: MediaType::Series,
                                title: hit.name,
                                year: hit.year,
                                overview: hit.overview,
                                poster_url: hit.poster_url,
                                tmdb_id: hit.tmdb_id,
                                tvdb_id: Some(hit.tvdb_id),
                                imdb_id: hit.imdb_id.or_else(|| Some(imdb.to_string())),
                                local_media_item_id: None,
                            });
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        tracing::warn!(
                            imdb_id = imdb,
                            error = %redact_urls_in_text(&err.to_string()),
                            "TVDB find_series_by_remote_id lookup failed"
                        );
                    }
                }
            }
        }
        if !resolved_tvdb_remote
            && let Some(tid) = tmdb_id
        {
            if seen_tmdb.contains(&tid) {
                resolved_tvdb_remote = true;
                tvdb_resolved_any = true;
            } else if let Ok(hits) = tvdb.find_all_series_by_remote_id(&tid.to_string()).await {
                // Verify numeric remote-ID candidates against `series_extended.tmdb_id` so bare
                // integers from other namespaces (TVMaze/TV.com/AniDB) never return wrong shows
                // and colliding matches earlier in the array do not hide the real TMDB match.
                for hit in hits.into_iter().take(5) {
                    if let Ok(Some(ext)) = tvdb.series_extended(hit.tvdb_id).await
                        && ext.tmdb_id == Some(tid)
                    {
                        resolved_tvdb_remote = true;
                        tvdb_resolved_any = true;
                        if seen_tvdb.insert(ext.tvdb_id) && seen_tmdb.insert(tid) {
                            if let Some(ref i) = ext.imdb_id {
                                seen_imdb.insert(i.trim().to_ascii_lowercase());
                            }
                            results.push(LookupResultView {
                                media_type: MediaType::Series,
                                title: ext.name,
                                year: ext.year,
                                overview: ext.overview,
                                poster_url: ext.poster_url,
                                tmdb_id: Some(tid),
                                tvdb_id: Some(ext.tvdb_id),
                                imdb_id: ext.imdb_id,
                                local_media_item_id: None,
                            });
                        }
                        break;
                    }
                }
            }
        }
        if !resolved_tvdb_remote
            && let Some(q) = term.map(str::trim).filter(|s| !s.is_empty())
        {
            match tvdb.search_series(q, None).await {
                Ok(hits) if !hits.is_empty() => {
                    tvdb_resolved_any = true;
                    for h in hits {
                        let tmdb_dup = h.tmdb_id.is_some_and(|v| seen_tmdb.contains(&v));
                        let imdb_dup = h
                            .imdb_id
                            .as_deref()
                            .is_some_and(|i| seen_imdb.contains(&i.trim().to_ascii_lowercase()));
                        if !tmdb_dup && !imdb_dup && seen_tvdb.insert(h.tvdb_id) {
                            if let Some(v) = h.tmdb_id {
                                seen_tmdb.insert(v);
                            }
                            if let Some(ref i) = h.imdb_id {
                                seen_imdb.insert(i.trim().to_ascii_lowercase());
                            }
                            results.push(LookupResultView {
                                media_type: MediaType::Series,
                                title: h.name,
                                year: h.year,
                                overview: h.overview,
                                poster_url: h.poster_url,
                                tmdb_id: h.tmdb_id,
                                tvdb_id: Some(h.tvdb_id),
                                imdb_id: h.imdb_id,
                                local_media_item_id: None,
                            });
                        }
                    }
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(
                        term = q,
                        error = %redact_urls_in_text(&err.to_string()),
                        "TVDB search_series lookup failed"
                    );
                }
            }
        }
        tvdb_resolved_any
    }

    #[allow(clippy::too_many_arguments)]
    async fn lookup_series_tmdb(
        &self,
        term: Option<&str>,
        tvdb_id: Option<i32>,
        tmdb_id: Option<i32>,
        imdb_id: Option<&str>,
        results: &mut Vec<LookupResultView>,
        seen_tmdb: &mut HashSet<i32>,
        seen_tvdb: &mut HashSet<i32>,
        seen_imdb: &mut HashSet<String>,
    ) {
        let Ok(client) = self.settings.tmdb_client().await else {
            return;
        };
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
                        let tvdb_dup = details.tvdb_id.is_some_and(|v| seen_tvdb.contains(&v));
                        let imdb_dup = details
                            .imdb_id
                            .as_deref()
                            .is_some_and(|i| seen_imdb.contains(&i.trim().to_ascii_lowercase()));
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
}

async fn populate_local_ids_by_external(
    conn: &sea_orm::DatabaseConnection,
    provider: ExternalIdProvider,
    results: &mut [LookupResultView],
) -> Result<(), CoreError> {
    let unresolved_ids: Vec<String> = results
        .iter()
        .filter(|r| r.local_media_item_id.is_none())
        .filter_map(|r| match provider {
            ExternalIdProvider::Tvdb => r.tvdb_id.filter(|&id| id > 0).map(|id| id.to_string()),
            _ => r.tmdb_id.filter(|&id| id > 0).map(|id| id.to_string()),
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if unresolved_ids.is_empty() {
        return Ok(());
    }
    let ext_rows = media_external_ids::Entity::find()
        .filter(media_external_ids::Column::Provider.eq(provider.as_str()))
        .filter(media_external_ids::Column::ExternalId.is_in(unresolved_ids))
        .all(conn)
        .await?;
    let local_by_id: HashMap<i32, MediaItemId> = ext_rows
        .into_iter()
        .filter_map(|r| {
            r.external_id
                .parse::<i32>()
                .ok()
                .map(|eid| (eid, MediaItemId::new(r.media_item_id)))
        })
        .collect();
    for res in results {
        let key = match provider {
            ExternalIdProvider::Tvdb => res.tvdb_id,
            _ => res.tmdb_id,
        };
        if res.local_media_item_id.is_none()
            && let Some(eid) = key
            && let Some(&mid) = local_by_id.get(&eid)
        {
            res.local_media_item_id = Some(mid);
        }
    }
    Ok(())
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

impl ReadModelService {
    /// Fetches external TV series details (seasons, TVDB/IMDb IDs, status, network, runtime, genres)
    /// for lookup enrichment without exposing raw metadata clients outside `marquee-core`.
    /// Returns `Ok(None)` when neither TVDB nor TMDB is configured.
    pub async fn fetch_tv_lookup_enrichment(
        &self,
        tmdb_id: i32,
    ) -> Result<Option<TvLookupEnrichment>, CoreError> {
        self.fetch_tv_lookup_enrichment_by_ids(Some(tmdb_id), None)
            .await
    }

    /// Fetches TV lookup enrichment preferring TVDB v4 when `tvdb_id` and `tvdb_client` are
    /// available, falling back to TMDB `tv_details(tmdb_id)`.
    pub async fn fetch_tv_lookup_enrichment_by_ids(
        &self,
        tmdb_id: Option<i32>,
        tvdb_id: Option<i32>,
    ) -> Result<Option<TvLookupEnrichment>, CoreError> {
        if let Some(tid) = tvdb_id.filter(|&v| v > 0)
            && let Ok(tvdb) = self.settings.tvdb_client().await
            && let Ok(Some(ext)) = tvdb.series_extended(tid).await
        {
            return Ok(Some(TvLookupEnrichment {
                tvdb_id: Some(ext.tvdb_id),
                imdb_id: ext.imdb_id,
                status: ext.status.unwrap_or_else(|| "continuing".to_string()),
                network_name: ext.network_name,
                runtime_mins: ext.runtime_mins,
                genres: ext.genres,
                season_numbers: ext.season_numbers,
            }));
        }
        let Some(tmdb_val) = tmdb_id.filter(|&v| v > 0) else {
            return Ok(None);
        };
        let Ok(tmdb) = self.settings.tmdb_client().await else {
            return Ok(None);
        };
        let details = tmdb
            .tv_details(tmdb_val)
            .await
            .map_err(|e| CoreError::External(e.to_string()))?;
        Ok(Some(TvLookupEnrichment {
            tvdb_id: details.tvdb_id,
            imdb_id: details.imdb_id,
            status: details.status,
            network_name: details.network_name,
            runtime_mins: details.runtime_mins,
            genres: details.genres,
            season_numbers: details.seasons.into_iter().map(|s| s.season_number).collect(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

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
            .and(query_param("query", "fallback show"))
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

        let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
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
                tmdb_api_key: Some(secrecy::SecretString::from("test-key".to_string())),
                tvdb_api_key: None,
                tvdb_pin: None,
                mdblist_api_key: None,
                trakt_client_secret: None,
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

        let rm = ReadModelService::new(db, settings);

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
