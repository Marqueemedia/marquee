//! Movie discovery metadata lookup and catalog upsert for library scans.
//!
//! Owns `ScannerService::match_and_upsert_discovered_movie`. Does *not* own series/TVDB upserts
//! (`metadata_upsert::series`) or existing-target rematches (`metadata_upsert::rematch`).
//! Invariants: checks `import_exclusions` and `CancellationToken`, redacts upstream error logs,
//! and falls back cleanly to creating an unmatched movie item on transient provider errors.

use std::collections::HashSet;

use marquee_domain::{ExternalIdProvider, MediaItemId, MediaType};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::metadata::TmdbClient;
use tokio_util::sync::CancellationToken;

use super::super::ScannerService;
use super::super::tmdb_match::search_tmdb_id;
use crate::catalog::{UpsertAliasInput, UpsertMovieInput};
use crate::error::CoreError;

impl ScannerService {
    pub(super) async fn match_and_upsert_discovered_movie(
        &self,
        fallback_title: &str,
        fallback_year: Option<i32>,
        embedded_tmdb_id: Option<i32>,
        tmdb: Option<&TmdbClient>,
        excluded_tmdb_ids: &HashSet<i32>,
        cancel: &CancellationToken,
    ) -> Result<Option<(MediaItemId, bool)>, CoreError> {
        if cancel.is_cancelled() {
            return Err(CoreError::BadRequest("Library scan cancelled".to_string()));
        }
        if let Some(client) = tmdb {
            let searched_tid = match search_tmdb_id(
                client,
                MediaType::Movie,
                fallback_title,
                fallback_year,
                embedded_tmdb_id,
                cancel,
            )
            .await
            {
                Ok(tid) => tid,
                Err(_err) if cancel.is_cancelled() => {
                    return Err(CoreError::BadRequest("Library scan cancelled".to_string()));
                }
                Err(err) => {
                    tracing::warn!(
                        title = %fallback_title,
                        error = %redact_secrets_in_text(&err.to_string()),
                        "failed searching TMDB for movie during scan; creating unmatched item"
                    );
                    None
                }
            };
            if let Some(tid) = searched_tid {
                if excluded_tmdb_ids.contains(&tid) {
                    tracing::info!(
                        title = %fallback_title,
                        tmdb_id = tid,
                        "skipping excluded movie during library scan"
                    );
                    return Ok(None);
                }
                if cancel.is_cancelled() {
                    return Err(CoreError::BadRequest("Library scan cancelled".to_string()));
                }
                match client.movie_details(tid).await {
                    Ok(details) => {
                        let mut external_ids =
                            vec![(ExternalIdProvider::TmdbMovie, details.tmdb_id.to_string())];
                        if let Some(ref imdb) = details.imdb_id {
                            external_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
                        }
                        let mut aliases = Vec::new();
                        if let Some(orig) = details
                            .original_title
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(&details.title))
                        {
                            aliases.push(UpsertAliasInput {
                                alias: orig.to_string(),
                                language: details.original_language.clone(),
                                source: "tmdb".to_string(),
                            });
                        }
                        let col_tmdb_id = details.collection_tmdb_id;
                        let item = self
                            .catalog
                            .upsert_movie(UpsertMovieInput {
                                title: details.title,
                                year: details.year.or(fallback_year),
                                overview: details.overview,
                                status: Some(details.status),
                                poster_url: details.poster_url,
                                backdrop_url: details.backdrop_url,
                                runtime_mins: details.runtime_mins,
                                content_rating: details.content_rating,
                                original_language: details.original_language,
                                collection_id: None,
                                in_cinemas_date: details.in_cinemas_date,
                                digital_release_date: details.digital_release_date,
                                physical_release_date: details.physical_release_date,
                                external_ids,
                                aliases,
                                genres: details.genres,
                                synced_now: true,
                            })
                            .await?;
                        if let Some(col_tid) = col_tmdb_id
                            && !cancel.is_cancelled()
                            && let Err(err) = self
                                .catalog
                                .ensure_collection_from_tmdb(client, col_tid)
                                .await
                        {
                            tracing::warn!(
                                media_item_id = %item.id,
                                collection_tmdb_id = col_tid,
                                error = %redact_secrets_in_text(&err.to_string()),
                                "failed syncing collection during library scan"
                            );
                        }
                        return Ok(Some((item.id, true)));
                    }
                    Err(err) => {
                        if cancel.is_cancelled() {
                            return Err(CoreError::BadRequest("Library scan cancelled".to_string()));
                        }
                        tracing::warn!(
                            title = %fallback_title,
                            tmdb_id = tid,
                            error = %redact_secrets_in_text(&err.to_string()),
                            "failed fetching TMDB movie details during scan; creating unmatched item"
                        );
                    }
                }
            }
        }

        if cancel.is_cancelled() {
            return Err(CoreError::BadRequest("Library scan cancelled".to_string()));
        }
        let item = self
            .catalog
            .upsert_movie(UpsertMovieInput {
                title: fallback_title.to_string(),
                year: fallback_year,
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
                external_ids: Vec::new(),
                aliases: Vec::new(),
                genres: Vec::new(),
                synced_now: false,
            })
            .await?;
        Ok(Some((item.id, false)))
    }
}
