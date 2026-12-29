//! Cancellable TMDB and TVDB ID search loops with year-filtered and unfiltered fallback passes.
//!
//! Owns `search_tmdb_id` and `search_tvdb_id`. Does *not* own title normalization
//! (`tmdb_match::normalize`) or hit scoring (`tmdb_match::scoring`).
//! Invariant: honors `CancellationToken` before every upstream search request.

use marquee_domain::MediaType;
use marquee_integrations::metadata::{TmdbClient, TmdbSearchResult, TvdbClient, TvdbSearchResult};
use tokio_util::sync::CancellationToken;

use super::normalize::build_tmdb_search_queries;
use super::scoring::select_best_tmdb_hit;

pub(in crate::scanner) async fn search_tmdb_id(
    client: &TmdbClient,
    media_type: MediaType,
    title: &str,
    year: Option<i32>,
    embedded_id: Option<i32>,
    cancel: &CancellationToken,
) -> Result<Option<i32>, anyhow::Error> {
    if let Some(tid) = embedded_id {
        return Ok(Some(tid));
    }
    let query_variants = build_tmdb_search_queries(title);

    for q in &query_variants {
        if cancel.is_cancelled() {
            anyhow::bail!("Library scan cancelled");
        }
        let hits = if media_type == MediaType::Movie {
            client.search_movie(q, year).await?
        } else {
            client.search_tv(q, year).await?
        };
        if let Some(tid) = select_best_tmdb_hit(&hits, title, year) {
            return Ok(Some(tid));
        }
    }

    if year.is_some() {
        for q in &query_variants {
            if cancel.is_cancelled() {
                anyhow::bail!("Library scan cancelled");
            }
            let fallback_hits = if media_type == MediaType::Movie {
                client.search_movie(q, None).await?
            } else {
                client.search_tv(q, None).await?
            };
            if let Some(tid) = select_best_tmdb_hit(&fallback_hits, title, year) {
                return Ok(Some(tid));
            }
        }
    }

    Ok(None)
}

/// Searches TVDB v4 for the best matching series ID using the same title-normalization
/// and year-gating heuristics as TMDB matching.
pub(in crate::scanner) async fn search_tvdb_id(
    client: &TvdbClient,
    title: &str,
    year: Option<i32>,
    embedded_id: Option<i32>,
    cancel: &CancellationToken,
) -> Result<Option<i32>, anyhow::Error> {
    if let Some(tid) = embedded_id {
        return Ok(Some(tid));
    }
    let query_variants = build_tmdb_search_queries(title);

    let to_scored_hits = |raw: Vec<TvdbSearchResult>| -> Vec<TmdbSearchResult> {
        let mut out = Vec::with_capacity(raw.len());
        for h in raw {
            let tvdb_id = h.tvdb_id;
            let year = h.year;
            let primary_name = h.name.clone();
            let aliases = h.aliases;
            out.push(TmdbSearchResult {
                tmdb_id: tvdb_id,
                title: h.name,
                original_title: h.original_name,
                year,
                overview: h.overview,
                poster_url: h.poster_url,
                backdrop_url: None,
                vote_average: None,
            });
            for alias in aliases.into_iter().take(6) {
                if alias.trim().is_empty() || alias.eq_ignore_ascii_case(&primary_name) {
                    continue;
                }
                out.push(TmdbSearchResult {
                    tmdb_id: tvdb_id,
                    title: alias,
                    original_title: Some(primary_name.clone()),
                    year,
                    overview: None,
                    poster_url: None,
                    backdrop_url: None,
                    vote_average: None,
                });
            }
        }
        out
    };

    for q in &query_variants {
        if cancel.is_cancelled() {
            anyhow::bail!("Library scan cancelled");
        }
        let hits = to_scored_hits(client.search_series(q, year).await?);
        if let Some(tid) = select_best_tmdb_hit(&hits, title, year) {
            return Ok(Some(tid));
        }
    }

    if year.is_some() {
        for q in &query_variants {
            if cancel.is_cancelled() {
                anyhow::bail!("Library scan cancelled");
            }
            let fallback_hits = to_scored_hits(client.search_series(q, None).await?);
            if let Some(tid) = select_best_tmdb_hit(&fallback_hits, title, year) {
                return Ok(Some(tid));
            }
        }
    }

    Ok(None)
}
