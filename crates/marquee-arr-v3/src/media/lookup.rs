use std::sync::Arc;

use axum::{
    Json,
    extract::{Query, State},
};
use serde::Deserialize;
use serde_json::{Value, json};

use marquee_core::AppRuntime;
use marquee_domain::MediaType;

use crate::{ArrError, ArrPrincipal};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LookupQuery {
    pub term: Option<String>,
    pub tmdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub tvdb_id: Option<i32>,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ParsedLookupTerm {
    term: Option<String>,
    tmdb_id: Option<i32>,
    tvdb_id: Option<i32>,
    imdb_id: Option<String>,
}

fn strip_ascii_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    s.get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))
        .map(|_| &s[prefix.len()..])
}

fn parse_lookup_term(term: Option<&str>) -> ParsedLookupTerm {
    let Some(raw) = term.map(str::trim).filter(|s| !s.is_empty()) else {
        return ParsedLookupTerm::default();
    };
    if let Some(rest) = strip_ascii_prefix(raw, "tmdb:")
        && let Ok(id) = rest.trim().parse::<i32>()
        && id > 0
    {
        return ParsedLookupTerm {
            tmdb_id: Some(id),
            ..Default::default()
        };
    }
    if let Some(rest) = strip_ascii_prefix(raw, "tvdb:")
        && let Ok(id) = rest.trim().parse::<i32>()
        && id > 0
    {
        return ParsedLookupTerm {
            tvdb_id: Some(id),
            ..Default::default()
        };
    }
    if let Some(rest) = strip_ascii_prefix(raw, "imdb:") {
        let trimmed = rest.trim();
        if !trimmed.is_empty() {
            return ParsedLookupTerm {
                imdb_id: Some(trimmed.to_string()),
                ..Default::default()
            };
        }
        return ParsedLookupTerm::default();
    }
    if let Some(digits) = strip_ascii_prefix(raw, "tt")
        && !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit())
    {
        return ParsedLookupTerm {
            imdb_id: Some(format!("tt{digits}")),
            ..Default::default()
        };
    }
    ParsedLookupTerm {
        term: Some(raw.to_string()),
        ..Default::default()
    }
}

pub async fn lookup_movies(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    Query(q): Query<LookupQuery>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let parsed = parse_lookup_term(q.term.as_deref());
    let hits = runtime
        .read_models
        .lookup_movies(
            parsed.term.as_deref(),
            q.tmdb_id.filter(|v| *v > 0).or(parsed.tmdb_id),
            q.imdb_id.as_deref().or(parsed.imdb_id.as_deref()),
        )
        .await?;
    let out: Vec<Value> = hits
        .into_iter()
        .map(|h| {
            json!({
                "title": h.title,
                "year": h.year.unwrap_or(0),
                "overview": h.overview.unwrap_or_default(),
                "tmdbId": h.tmdb_id.unwrap_or(0),
                "imdbId": h.imdb_id,
                "images": h.poster_url.map(|u| vec![json!({ "coverType": "poster", "remoteUrl": u })]).unwrap_or_default(),
            })
        })
        .collect();
    Ok(Json(Value::Array(out)))
}

pub async fn lookup_movie_by_tmdb(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    Query(q): Query<LookupQuery>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let tid = q
        .tmdb_id
        .filter(|v| *v > 0)
        .ok_or_else(|| ArrError::bad_request("Missing or invalid tmdbId query parameter"))?;
    let hits = runtime
        .read_models
        .lookup_movies(None, Some(tid), None)
        .await?;
    let first = hits
        .into_iter()
        .next()
        .ok_or_else(|| ArrError::not_found(format!("Movie with tmdbId={tid} not found")))?;
    Ok(Json(json!({
        "title": first.title,
        "year": first.year.unwrap_or(0),
        "overview": first.overview.unwrap_or_default(),
        "tmdbId": first.tmdb_id.unwrap_or(tid),
        "imdbId": first.imdb_id,
    })))
}

pub async fn lookup_movie_by_imdb(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    Query(q): Query<LookupQuery>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let imdb = q
        .imdb_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ArrError::bad_request("Missing imdbId query parameter"))?;
    let hits = runtime
        .read_models
        .lookup_movies(None, None, Some(imdb))
        .await?;
    let first = hits
        .into_iter()
        .next()
        .ok_or_else(|| ArrError::not_found(format!("Movie with imdbId={imdb} not found")))?;
    Ok(Json(json!({
        "title": first.title,
        "year": first.year.unwrap_or(0),
        "overview": first.overview.unwrap_or_default(),
        "tmdbId": first.tmdb_id.unwrap_or(0),
        "imdbId": first.imdb_id.unwrap_or_else(|| imdb.to_string()),
    })))
}

pub async fn lookup_series(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    Query(q): Query<LookupQuery>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let parsed = parse_lookup_term(q.term.as_deref());
    let hits = runtime
        .read_models
        .lookup_series(
            parsed.term.as_deref(),
            q.tvdb_id.filter(|v| *v > 0).or(parsed.tvdb_id),
            q.tmdb_id.filter(|v| *v > 0).or(parsed.tmdb_id),
            q.imdb_id.as_deref().or(parsed.imdb_id.as_deref()),
        )
        .await?;
    let out: Vec<Value> = hits
        .into_iter()
        .map(|h| {
            json!({
                "title": h.title,
                "year": h.year.unwrap_or(0),
                "overview": h.overview.unwrap_or_default(),
                "tvdbId": h.tvdb_id.unwrap_or(0),
                "tmdbId": h.tmdb_id.unwrap_or(0),
                "imdbId": h.imdb_id,
                "seriesType": if h.media_type == MediaType::Anime { "anime" } else { "standard" },
                "images": h.poster_url.map(|u| vec![json!({ "coverType": "poster", "remoteUrl": u })]).unwrap_or_default(),
            })
        })
        .collect();
    Ok(Json(Value::Array(out)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_lookup_term_handles_prefixes_and_edge_cases() {
        assert_eq!(
            parse_lookup_term(Some("tvdb:371980")),
            ParsedLookupTerm {
                tvdb_id: Some(371980),
                ..Default::default()
            }
        );
        assert_eq!(
            parse_lookup_term(Some("TMDB: 438631")),
            ParsedLookupTerm {
                tmdb_id: Some(438631),
                ..Default::default()
            }
        );
        assert_eq!(
            parse_lookup_term(Some("IMDB:tt1160419")),
            ParsedLookupTerm {
                imdb_id: Some("tt1160419".to_string()),
                ..Default::default()
            }
        );
        assert_eq!(
            parse_lookup_term(Some("TT1160419")),
            ParsedLookupTerm {
                imdb_id: Some("tt1160419".to_string()),
                ..Default::default()
            }
        );
        // Bare "tt" must stay a search term, not an IMDb ID.
        assert_eq!(
            parse_lookup_term(Some("tt")),
            ParsedLookupTerm {
                term: Some("tt".to_string()),
                ..Default::default()
            }
        );
        // Empty "imdb:" produces no lookup criteria.
        assert_eq!(parse_lookup_term(Some("imdb:")), ParsedLookupTerm::default());
        // Non-positive tmdb/tvdb IDs fall back to plain term search.
        assert_eq!(
            parse_lookup_term(Some("tmdb:0")),
            ParsedLookupTerm {
                term: Some("tmdb:0".to_string()),
                ..Default::default()
            }
        );
    }
}
