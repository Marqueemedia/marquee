//! Read-only movie lookup (`ReadModelService::lookup_movies`) across local catalog and TMDB.
//!
//! Owns indexed local movie matching, TMDB enrichment, and deduplication by TMDB/IMDb IDs.
//! Does *not* own series/anime lookup (`lookup::series`) or Discover shelves (`super::discover`).
//! Invariants: strictly `ReadDb`; redacts URLs in upstream error logs.

use std::collections::{BTreeSet, HashSet};

use marquee_db::entities::{media_external_ids, media_items};
use marquee_domain::{ExternalIdProvider, MediaItemId, MediaType};
use marquee_integrations::http::redact_urls_in_text;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};

use super::{
    fetch_external_ids_map, populate_local_ids_by_external, search_local_media_items,
    validate_lookup_inputs,
};
use crate::error::CoreError;
use crate::read_models::ReadModelService;
use crate::read_models::types::LookupResultView;

impl ReadModelService {
    /// Lookup movies by search term, TMDB ID, or IMDb ID (checks local catalog and optionally TMDB).
    pub async fn lookup_movies(
        &self,
        term: Option<&str>,
        tmdb_id: Option<i32>,
        imdb_id: Option<&str>,
    ) -> Result<Vec<LookupResultView>, CoreError> {
        validate_lookup_inputs(term, None, tmdb_id, imdb_id)?;

        let mut results: Vec<LookupResultView> = Vec::new();
        let mut seen_tmdb: HashSet<i32> = HashSet::new();
        let mut seen_imdb: HashSet<String> = HashSet::new();
        let conn = self.db.read().conn();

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
            let norm_imdb = imdb.to_ascii_lowercase();
            let rows = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::Provider.eq(ExternalIdProvider::Imdb.as_str()))
                .filter(media_external_ids::Column::ExternalId.eq(norm_imdb))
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
            let ext_map = fetch_external_ids_map(conn, &ids).await?;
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
                                    original_title: details.original_title,
                                    backdrop_url: details.backdrop_url,
                                    status: Some(details.status),
                                    original_language: details.original_language,
                                    runtime_mins: details.runtime_mins,
                                    genres: details.genres,
                                    content_rating: details.content_rating,
                                    studio: details.studio,
                                    youtube_trailer_id: details.youtube_trailer_id,
                                    popularity: details.popularity,
                                    tmdb_rating: details.vote_average,
                                    tmdb_votes: details.vote_count,
                                    in_cinemas_date: details.in_cinemas_date,
                                    digital_release_date: details.digital_release_date,
                                    physical_release_date: details.physical_release_date,
                                    ..Default::default()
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
                            "TMDB search_movie lookup failed"
                        );
                    }
                }
            }
        }

        populate_local_ids_by_external(conn, ExternalIdProvider::TmdbMovie, &mut results).await?;
        Ok(results)
    }
}
