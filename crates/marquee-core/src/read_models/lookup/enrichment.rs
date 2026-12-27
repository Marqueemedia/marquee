//! Read-only TV lookup enrichment across TVDB v4 and TMDB `tv_details`.
//!
//! Owns `fetch_tv_lookup_enrichment` and `fetch_tv_lookup_enrichment_by_ids` on
//! [`ReadModelService`]. Does *not* own catalog search (`lookup::movies`, `lookup::series`).
//! Invariants: redacts URLs in upstream error messages before returning `CoreError::External`.

use marquee_integrations::http::redact_urls_in_text;

use crate::error::CoreError;
use crate::read_models::ReadModelService;
use crate::read_models::types::TvLookupEnrichment;

impl ReadModelService {
    /// Fetches external TV series details for lookup enrichment without exposing raw metadata
    /// clients outside `marquee-core`. Returns `Ok(None)` when neither TVDB nor TMDB is configured.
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
                original_title: ext.original_name,
                backdrop_url: ext.backdrop_url,
                content_rating: ext.content_rating,
                original_language: ext.original_language,
                air_time: ext.airs_time,
                tmdb_rating: None,
                tmdb_votes: None,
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
            .map_err(|e| CoreError::External(redact_urls_in_text(&e.to_string())))?;
        Ok(Some(TvLookupEnrichment {
            tvdb_id: details.tvdb_id,
            imdb_id: details.imdb_id,
            status: details.status,
            network_name: details.network_name,
            runtime_mins: details.runtime_mins,
            genres: details.genres,
            season_numbers: details.seasons.into_iter().map(|s| s.season_number).collect(),
            original_title: details.original_name,
            backdrop_url: details.backdrop_url,
            content_rating: details.content_rating,
            original_language: details.original_language,
            air_time: None,
            tmdb_rating: details.vote_average,
            tmdb_votes: details.vote_count,
        }))
    }
}
