//! Read-only series/anime lookup (`ReadModelService::lookup_series`) across local, TVDB, and TMDB.
//!
//! Owns TVDB-first resolution with bounded concurrent candidate verification and TMDB fallback.
//! Does *not* own movie lookup (`lookup::movies`) or enrichment (`lookup::enrichment`).
//! Invariants: strictly `ReadDb`; caps and times out TVDB remote-ID fanout and redacts error URLs.

use std::collections::{BTreeSet, HashSet};
use std::str::FromStr;
use std::time::Duration;

use marquee_db::entities::{media_external_ids, media_items};
use marquee_domain::{ExternalIdProvider, MediaItemId, MediaType};
use marquee_integrations::http::redact_urls_in_text;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
use tokio::task::JoinSet;

use super::{
    fetch_external_ids_map, populate_local_ids_by_external, search_local_media_items,
    validate_lookup_inputs,
};
use crate::error::CoreError;
use crate::read_models::ReadModelService;
use crate::read_models::types::LookupResultView;

const TVDB_REMOTE_ID_VERIFY_TIMEOUT: Duration = Duration::from_secs(15);

impl ReadModelService {
    /// Lookup series/anime by search term, TVDB ID, TMDB ID, or IMDb ID
    /// (checks local catalog, then TVDB, falling back to TMDB).
    pub async fn lookup_series(
        &self,
        term: Option<&str>,
        tvdb_id: Option<i32>,
        tmdb_id: Option<i32>,
        imdb_id: Option<&str>,
    ) -> Result<Vec<LookupResultView>, CoreError> {
        validate_lookup_inputs(term, tvdb_id, tmdb_id, imdb_id)?;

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
            let norm_imdb = imdb.to_ascii_lowercase();
            let rows = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::Provider.eq(ExternalIdProvider::Imdb.as_str()))
                .filter(media_external_ids::Column::ExternalId.eq(norm_imdb))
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
            let ext_map = fetch_external_ids_map(conn, &ids).await?;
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
                    original_title: item.original_title,
                    backdrop_url: item.backdrop_url,
                    status: Some(item.status),
                    original_language: item.original_language,
                    runtime_mins: item.runtime_mins,
                    content_rating: item.content_rating,
                    tmdb_rating: item.tmdb_rating,
                    tmdb_votes: item.tmdb_votes,
                    imdb_rating: item.imdb_rating,
                    imdb_votes: item.imdb_votes,
                    ..Default::default()
                });
            }
        }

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
        populate_local_ids_by_external(conn, ExternalIdProvider::TmdbTv, &mut results).await?;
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
                                original_title: ext.original_name,
                                backdrop_url: ext.backdrop_url,
                                status: ext.status,
                                original_language: ext.original_language,
                                runtime_mins: ext.runtime_mins,
                                genres: ext.genres,
                                content_rating: ext.content_rating,
                                air_time: ext.airs_time,
                                ..Default::default()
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
                                original_title: hit.original_name,
                                status: hit.status,
                                original_language: hit.original_language,
                                ..Default::default()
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
            } else {
                match tvdb.find_all_series_by_remote_id(&tid.to_string()).await {
                    Ok(hits) => {
                        // Verify up to 5 candidates concurrently under a bounded timeout so slow
                        // upstream responses never stack sequentially into >75s stalls.
                        let mut join_set = JoinSet::new();
                        for hit in hits.into_iter().take(5) {
                            let tvdb_clone = tvdb.clone();
                            let candidate_id = hit.tvdb_id;
                            join_set.spawn(async move {
                                (candidate_id, tvdb_clone.series_extended(candidate_id).await)
                            });
                        }
                        let matched_ext = tokio::time::timeout(
                            TVDB_REMOTE_ID_VERIFY_TIMEOUT,
                            async {
                                while let Some(joined) = join_set.join_next().await {
                                    match joined {
                                        Ok((_, Ok(Some(ext)))) if ext.tmdb_id == Some(tid) => {
                                            return Some(ext);
                                        }
                                        Ok((cid, Err(err))) => {
                                            tracing::warn!(
                                                tvdb_id = cid,
                                                tmdb_id = tid,
                                                error = %redact_urls_in_text(&err.to_string()),
                                                "TVDB candidate series_extended check failed"
                                            );
                                        }
                                        _ => {}
                                    }
                                }
                                None
                            },
                        )
                        .await
                        .unwrap_or_else(|_| {
                            tracing::warn!(
                                tmdb_id = tid,
                                "TVDB remote-ID candidate verification timed out"
                            );
                            None
                        });
                        if let Some(ext) = matched_ext {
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
                                    original_title: ext.original_name,
                                    backdrop_url: ext.backdrop_url,
                                    status: ext.status,
                                    original_language: ext.original_language,
                                    runtime_mins: ext.runtime_mins,
                                    genres: ext.genres,
                                    content_rating: ext.content_rating,
                                    air_time: ext.airs_time,
                                    ..Default::default()
                                });
                            }
                        }
                    }
                    Err(err) => {
                        tracing::warn!(
                            tmdb_id = tid,
                            error = %redact_urls_in_text(&err.to_string()),
                            "TVDB find_all_series_by_remote_id lookup failed"
                        );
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
                                original_title: h.original_name,
                                status: h.status,
                                original_language: h.original_language,
                                ..Default::default()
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
                                original_title: hit.original_title,
                                backdrop_url: hit.backdrop_url,
                                tmdb_rating: hit.vote_average,
                                ..Default::default()
                            });
                        }
                    }
                    Ok(None) => {}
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
                                original_title: hit.original_title,
                                backdrop_url: hit.backdrop_url,
                                tmdb_rating: hit.vote_average,
                                ..Default::default()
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
                                original_title: details.original_name,
                                backdrop_url: details.backdrop_url,
                                status: Some(details.status),
                                original_language: details.original_language,
                                runtime_mins: details.runtime_mins,
                                genres: details.genres,
                                content_rating: details.content_rating,
                                tmdb_rating: details.vote_average,
                                tmdb_votes: details.vote_count,
                                ..Default::default()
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
                                original_title: h.original_title,
                                backdrop_url: h.backdrop_url,
                                tmdb_rating: h.vote_average,
                                ..Default::default()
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
