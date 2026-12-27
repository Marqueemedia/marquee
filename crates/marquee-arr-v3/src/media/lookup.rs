//! Arr v3 `/movie/lookup`, `/movie/lookup/tmdb`, `/movie/lookup/imdb`, and `/series/lookup` handlers.
//!
//! Owns parsing Arr lookup prefixes (`tmdb:`, `tvdb:`, `imdb:`, `tt*`), enriching matches already
//! present in scoped libraries, and formatting unadded Radarr/Sonarr lookup DTOs. Does *not* call
//! external metadata APIs directly (`marquee-core::catalog`).
//! Invariant: read-only (`library.view`) with bounded metadata lookup timeouts and zero SeaORM access.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use axum::{Json, extract::State};
use serde_json::{Value, json};

use marquee_core::{AppRuntime, LookupResultView, TargetListFilter};
use marquee_domain::MediaType;

use super::{
    MediaCoverCtx, arr_lookup_images_json, arr_original_language, format_arr_utc_datetime,
    list_targets_with_filter, load_mediacover_ctx, make_clean_title, make_title_slug,
    movie_to_arr_json, normalize_radarr_status, normalize_sonarr_status, root_folder_path_map,
    series_to_arr_json,
};
use crate::{ArrError, ArrPrincipal, ArrScope, ArrScopeExt};

const LOOKUP_TMDB_DETAIL_TIMEOUT_SECS: u64 = 3;
const MAX_CONCURRENT_LOOKUP_ENRICHMENTS: usize = 5;
const MAX_LOOKUP_TERM_LEN: usize = 256;

fn validate_lookup_term(raw: Option<&str>) -> Result<Option<&str>, ArrError> {
    if let Some(t) = raw
        && t.len() > MAX_LOOKUP_TERM_LEN
    {
        return Err(ArrError::bad_request(format!(
            "Lookup 'term' must not exceed {MAX_LOOKUP_TERM_LEN} characters"
        )));
    }
    Ok(raw)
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

async fn try_enrich_local_hit(
    runtime: &AppRuntime,
    scope: ArrScope,
    allowed_lib_ids: &HashSet<i64>,
    rf_map: &HashMap<i64, String>,
    cover_ctx: &MediaCoverCtx,
    hit: &LookupResultView,
    expect_movie: bool,
) -> Result<Option<Value>, ArrError> {
    let Some(item_id) = hit.local_media_item_id else {
        return Ok(None);
    };
    if allowed_lib_ids.is_empty() {
        return Ok(None);
    }
    let summaries = list_targets_with_filter(
        runtime,
        TargetListFilter {
            library_id: scope.library_id(),
            media_item_id: Some(item_id),
            ..Default::default()
        },
    )
    .await?;
    let Some(summary) = summaries
        .into_iter()
        .find(|s| allowed_lib_ids.contains(&s.library_id.as_i64()))
    else {
        return Ok(None);
    };
    let detail = runtime.targets.get_target(summary.id).await?;
    let item = runtime.catalog.get_item(item_id).await?;
    let json_val = if expect_movie {
        movie_to_arr_json(&detail, &item, rf_map, cover_ctx)
    } else {
        series_to_arr_json(&detail, &item, rf_map, cover_ctx)
    };
    Ok(Some(json_val))
}

fn unadded_movie_lookup_json(
    runtime: &AppRuntime,
    cover_ctx: &MediaCoverCtx,
    h: LookupResultView,
    fallback_tmdb: Option<i32>,
    fallback_imdb: Option<&str>,
) -> Value {
    let images = arr_lookup_images_json(
        runtime,
        cover_ctx.scope,
        &cover_ctx.base_path,
        cover_ctx.cache_enabled,
        h.poster_url.as_deref(),
        h.backdrop_url.as_deref(),
    );
    let orig_title = h.original_title.unwrap_or_else(|| h.title.clone());
    let norm_status = h
        .status
        .as_deref()
        .map(normalize_radarr_status)
        .unwrap_or("released");
    let mut obj = json!({
        "title": h.title,
        "originalTitle": orig_title,
        "originalLanguage": arr_original_language(h.original_language.as_deref()),
        "alternateTitles": [],
        "sortTitle": h.title.to_ascii_lowercase(),
        "cleanTitle": make_clean_title(&h.title),
        "titleSlug": make_title_slug(&h.title),
        "status": norm_status,
        "year": h.year.unwrap_or(0),
        "overview": h.overview.unwrap_or_default(),
        "tmdbId": h.tmdb_id.or(fallback_tmdb).unwrap_or(0),
        "imdbId": h.imdb_id.or_else(|| fallback_imdb.map(str::to_string)).unwrap_or_default(),
        "images": images,
        "genres": h.genres,
        "tags": [],
        "runtime": h.runtime_mins.unwrap_or(0),
        "certification": h.content_rating.unwrap_or_default(),
        "studio": h.studio.unwrap_or_default(),
        "youTubeTrailerId": h.youtube_trailer_id.unwrap_or_default(),
        "popularity": h.popularity.unwrap_or(0.0),
        "ratings": {
            "imdb": { "votes": h.imdb_votes.unwrap_or(0), "value": h.imdb_rating.unwrap_or(0.0), "type": "user" },
            "tmdb": { "votes": h.tmdb_votes.unwrap_or(0), "value": h.tmdb_rating.unwrap_or(0.0), "type": "user" },
        },
        "hasFile": false,
        "monitored": false,
        "isAvailable": true,
        "minimumAvailability": "released",
    });
    if let Some(map) = obj.as_object_mut() {
        let in_cinemas = format_arr_utc_datetime(h.in_cinemas_date.as_deref());
        let digital_rel = format_arr_utc_datetime(h.digital_release_date.as_deref());
        let physical_rel = format_arr_utc_datetime(h.physical_release_date.as_deref());
        if let Some(dt) = in_cinemas.clone() {
            map.insert("inCinemas".to_string(), json!(dt));
        }
        if let Some(dt) = digital_rel.clone() {
            map.insert("digitalRelease".to_string(), json!(dt));
        }
        if let Some(dt) = physical_rel.clone() {
            map.insert("physicalRelease".to_string(), json!(dt));
        }
        if let Some(rel) = digital_rel.or(physical_rel).or(in_cinemas) {
            map.insert("releaseDate".to_string(), json!(rel));
        }
    }
    obj
}

pub async fn lookup_movies(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: crate::ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let parsed = parse_lookup_term(validate_lookup_term(q.get_str("term"))?);
    let hits = runtime
        .read_models
        .lookup_movies(
            parsed.term.as_deref(),
            q.get_i32("tmdbId").filter(|v| *v > 0).or(parsed.tmdb_id),
            q.get_non_empty_str("imdbId").or(parsed.imdb_id.as_deref()),
        )
        .await?;

    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    let movie_lib_ids: HashSet<i64> = libs
        .iter()
        .filter(|l| l.media_type == MediaType::Movie && scope.allows_library(l.id, l.media_type))
        .map(|l| l.id.as_i64())
        .collect();

    let cover_ctx = load_mediacover_ctx(&runtime, scope).await;
    let mut out = Vec::with_capacity(hits.len());
    for h in hits {
        if let Some(enriched) =
            try_enrich_local_hit(&runtime, scope, &movie_lib_ids, &rf_map, &cover_ctx, &h, true)
                .await?
        {
            out.push(enriched);
        } else {
            out.push(unadded_movie_lookup_json(
                &runtime,
                &cover_ctx,
                h,
                None,
                None,
            ));
        }
    }
    Ok(Json(Value::Array(out)))
}

pub async fn lookup_movie_by_tmdb(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: crate::ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let tid = q
        .get_i32("tmdbId")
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

    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    let movie_lib_ids: HashSet<i64> = libs
        .iter()
        .filter(|l| l.media_type == MediaType::Movie && scope.allows_library(l.id, l.media_type))
        .map(|l| l.id.as_i64())
        .collect();

    let cover_ctx = load_mediacover_ctx(&runtime, scope).await;
    if let Some(enriched) =
        try_enrich_local_hit(&runtime, scope, &movie_lib_ids, &rf_map, &cover_ctx, &first, true)
            .await?
    {
        return Ok(Json(enriched));
    }
    Ok(Json(unadded_movie_lookup_json(
        &runtime,
        &cover_ctx,
        first,
        Some(tid),
        None,
    )))
}

pub async fn lookup_movie_by_imdb(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: crate::ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let imdb = q
        .get_non_empty_str("imdbId")
        .ok_or_else(|| ArrError::bad_request("Missing imdbId query parameter"))?;
    let hits = runtime
        .read_models
        .lookup_movies(None, None, Some(imdb))
        .await?;
    let first = hits
        .into_iter()
        .next()
        .ok_or_else(|| ArrError::not_found(format!("Movie with imdbId={imdb} not found")))?;

    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    let movie_lib_ids: HashSet<i64> = libs
        .iter()
        .filter(|l| l.media_type == MediaType::Movie && scope.allows_library(l.id, l.media_type))
        .map(|l| l.id.as_i64())
        .collect();

    let cover_ctx = load_mediacover_ctx(&runtime, scope).await;
    if let Some(enriched) =
        try_enrich_local_hit(&runtime, scope, &movie_lib_ids, &rf_map, &cover_ctx, &first, true)
            .await?
    {
        return Ok(Json(enriched));
    }
    Ok(Json(unadded_movie_lookup_json(
        &runtime,
        &cover_ctx,
        first,
        None,
        Some(imdb),
    )))
}

pub async fn lookup_series(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: crate::ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let parsed = parse_lookup_term(validate_lookup_term(q.get_str("term"))?);
    let req_tvdb = q.get_i32("tvdbId").filter(|v| *v > 0).or(parsed.tvdb_id);
    let req_tmdb = q.get_i32("tmdbId").filter(|v| *v > 0).or(parsed.tmdb_id);
    let req_imdb = q.get_non_empty_str("imdbId").or(parsed.imdb_id.as_deref());

    let hits = runtime
        .read_models
        .lookup_series(parsed.term.as_deref(), req_tvdb, req_tmdb, req_imdb)
        .await?;

    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    let episodic_lib_ids: HashSet<i64> = libs
        .iter()
        .filter(|l| {
            matches!(l.media_type, MediaType::Series | MediaType::Anime)
                && scope.allows_library(l.id, l.media_type)
        })
        .map(|l| l.id.as_i64())
        .collect();

    let cover_ctx = load_mediacover_ctx(&runtime, scope).await;
    let mut local_enriched: Vec<Option<Value>> = Vec::with_capacity(hits.len());
    let mut local_items: Vec<Option<marquee_core::MediaItemDetail>> =
        Vec::with_capacity(hits.len());
    let mut remote_join = tokio::task::JoinSet::new();
    let mut queued_enrichments = 0usize;

    for (idx, h) in hits.iter().enumerate() {
        if let Some(enriched) =
            try_enrich_local_hit(&runtime, scope, &episodic_lib_ids, &rf_map, &cover_ctx, h, false)
                .await?
        {
            local_enriched.push(Some(enriched));
            local_items.push(None);
            continue;
        }
        local_enriched.push(None);
        if let Some(item_id) = h.local_media_item_id {
            local_items.push(runtime.catalog.get_item(item_id).await.ok());
            continue;
        }
        local_items.push(None);
        let tmdb_id = h.tmdb_id.unwrap_or(0);
        let tvdb_id = h.tvdb_id.unwrap_or(0);
        if queued_enrichments < MAX_CONCURRENT_LOOKUP_ENRICHMENTS && (tmdb_id > 0 || tvdb_id > 0) {
            queued_enrichments += 1;
            let rt = Arc::clone(&runtime);
            remote_join.spawn(async move {
                let res = tokio::time::timeout(
                    Duration::from_secs(LOOKUP_TMDB_DETAIL_TIMEOUT_SECS),
                    rt.read_models.fetch_tv_lookup_enrichment_by_ids(
                        (tmdb_id > 0).then_some(tmdb_id),
                        (tvdb_id > 0).then_some(tvdb_id),
                    ),
                )
                .await;
                let details = match res {
                    Ok(Ok(d)) => d,
                    _ => None,
                };
                (idx, details)
            });
        }
    }

    let mut remote_details: HashMap<usize, _> = HashMap::new();
    while let Some(joined) = remote_join.join_next().await {
        if let Ok((idx, Some(details))) = joined {
            remote_details.insert(idx, details);
        }
    }

    let mut out = Vec::with_capacity(hits.len());
    for (idx, h) in hits.into_iter().enumerate() {
        if let Some(enriched) = local_enriched[idx].take() {
            out.push(enriched);
            continue;
        }

        let mut tvdb_id = h.tvdb_id.unwrap_or(0);
        let tmdb_id = h.tmdb_id.unwrap_or(0);
        let mut imdb_id = h.imdb_id.clone();
        let mut status = h
            .status
            .as_deref()
            .map(normalize_sonarr_status)
            .unwrap_or("continuing")
            .to_string();
        let mut network = String::new();
        let mut air_time = h.air_time.clone().unwrap_or_default();
        let mut runtime_mins = h.runtime_mins.unwrap_or(0);
        let mut genres: Vec<String> = h.genres.clone();
        let mut seasons: Vec<Value> = Vec::new();
        let mut backdrop_url = h.backdrop_url.clone();
        let mut original_language = h.original_language.clone();
        let mut certification = h.content_rating.clone().unwrap_or_default();
        let mut rating_votes = h.imdb_votes.or(h.tmdb_votes).unwrap_or(0);
        let mut rating_value = h.imdb_rating.or(h.tmdb_rating).unwrap_or(0.0);

        if let Some(local_item) = local_items[idx].take() {
            status = normalize_sonarr_status(&local_item.status).to_string();
            network = local_item
                .series_details
                .as_ref()
                .and_then(|d| d.network_name.clone())
                .unwrap_or_default();
            if let Some(at) = local_item
                .series_details
                .as_ref()
                .and_then(|d| d.air_time.clone())
            {
                air_time = at;
            }
            runtime_mins = local_item.runtime_mins.unwrap_or(0);
            genres = local_item.genres.iter().map(|g| g.name.clone()).collect();
            if local_item.backdrop_url.is_some() {
                backdrop_url = local_item.backdrop_url;
            }
            if local_item.original_language.is_some() {
                original_language = local_item.original_language;
            }
            if let Some(cr) = local_item.content_rating {
                certification = cr;
            }
            rating_votes = local_item.imdb_votes.or(local_item.tmdb_votes).unwrap_or(0);
            rating_value = local_item
                .imdb_rating
                .or(local_item.tmdb_rating)
                .unwrap_or(0.0);
            seasons = local_item
                .seasons
                .iter()
                .map(|s| {
                    json!({
                        "seasonNumber": s.season_number,
                        "monitored": s.season_number > 0,
                    })
                })
                .collect();
        } else if let Some(details) = remote_details.remove(&idx) {
            if tvdb_id == 0
                && let Some(ext_tvdb) = details.tvdb_id
            {
                tvdb_id = ext_tvdb;
            }
            if imdb_id.is_none() {
                imdb_id = details.imdb_id;
            }
            status = normalize_sonarr_status(&details.status).to_string();
            network = details.network_name.unwrap_or_default();
            if let Some(at) = details.air_time {
                air_time = at;
            }
            runtime_mins = details.runtime_mins.unwrap_or(0);
            genres = details.genres;
            if details.backdrop_url.is_some() {
                backdrop_url = details.backdrop_url;
            }
            if details.original_language.is_some() {
                original_language = details.original_language;
            }
            if let Some(cr) = details.content_rating {
                certification = cr;
            }
            if details.tmdb_rating.is_some() || details.tmdb_votes.is_some() {
                rating_votes = details.tmdb_votes.unwrap_or(rating_votes);
                rating_value = details.tmdb_rating.unwrap_or(rating_value);
            }
            seasons = details
                .season_numbers
                .into_iter()
                .map(|season_number| {
                    json!({
                        "seasonNumber": season_number,
                        "monitored": season_number > 0,
                    })
                })
                .collect();
        }

        let images = arr_lookup_images_json(
            &runtime,
            cover_ctx.scope,
            &cover_ctx.base_path,
            cover_ctx.cache_enabled,
            h.poster_url.as_deref(),
            backdrop_url.as_deref(),
        );

        out.push(json!({
            "title": h.title,
            "alternateTitles": [],
            "sortTitle": h.title.to_ascii_lowercase(),
            "cleanTitle": make_clean_title(&h.title),
            "titleSlug": make_title_slug(&h.title),
            "year": h.year.unwrap_or(0),
            "status": status,
            "ended": status == "ended",
            "overview": h.overview.unwrap_or_default(),
            "network": network,
            "airTime": air_time,
            "runtime": runtime_mins,
            "genres": genres,
            "tags": [],
            "tvdbId": tvdb_id,
            "tmdbId": tmdb_id,
            "imdbId": imdb_id.unwrap_or_default(),
            "certification": certification,
            "ratings": { "votes": rating_votes, "value": rating_value },
            "originalLanguage": arr_original_language(original_language.as_deref()),
            "seriesType": if h.media_type == MediaType::Anime { "anime" } else { "standard" },
            "seasonFolder": true,
            "monitored": false,
            "useSceneNumbering": false,
            "seasons": seasons,
            "images": images,
        }));
    }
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
