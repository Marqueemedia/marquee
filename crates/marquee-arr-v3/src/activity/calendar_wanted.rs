//! Arr v3 `/calendar`, `/wanted/missing`, and `/wanted/cutoff` handlers.
//!
//! Owns projecting `ReadModelService` calendar and wanted read models into Radarr/Sonarr v3 DTOs
//! with shared pagination (`list_wanted_inner`). Does *not* own SQL read models (`marquee-core`).
//! Invariant: read-only `GET` handlers respecting `scoped_library_id`; zero direct SeaORM queries.

use std::sync::Arc;

use axum::extract::State;
use axum::Json;
use chrono::{Duration, NaiveDate, Utc};
use serde_json::{Value, json};

use marquee_core::{AppRuntime, AuthPrincipal, WantedFilter};
use marquee_domain::MediaType;

use crate::media::{
    MediaCoverCtx, format_arr_utc_datetime, format_single_episode_arr,
    load_target_detail_and_item_map, mediacover_cache_enabled, movie_to_arr_json,
    series_to_arr_json,
};
use crate::{ArrError, ArrPrincipal, ArrQuery, ArrScope, ArrScopeExt};

use super::{EmbedOptions, arr_page_response, scope_media_types};

const MAX_CALENDAR_SPAN_DAYS: i64 = 366;

fn parse_arr_date(raw: Option<&str>, default: NaiveDate) -> NaiveDate {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return default;
    };
    let date_part = s.get(..10).unwrap_or(s);
    NaiveDate::parse_from_str(date_part, "%Y-%m-%d").unwrap_or(default)
}

pub async fn list_calendar(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("calendar.view")?;
    let today = Utc::now().date_naive();
    let start = parse_arr_date(q.get_str("start"), today);
    let end = parse_arr_date(q.get_str("end"), start + Duration::days(30));
    let unmonitored = q.get_bool("unmonitored").unwrap_or(false);
    let include_episode_file = q.get_bool("includeEpisodeFile").unwrap_or(false);
    if end < start {
        return Ok(Json(Value::Array(Vec::new())));
    }
    if (end - start).num_days() > MAX_CALENDAR_SPAN_DAYS {
        return Err(ArrError::bad_request(format!(
            "Calendar date range cannot exceed {MAX_CALENDAR_SPAN_DAYS} days"
        )));
    }

    let entries: Vec<_> = runtime
        .read_models
        .calendar(start, end, unmonitored)
        .await?
        .into_iter()
        .filter(|e| scope.allows_library(e.library_id, e.media_type))
        .collect();

    let cover_ctx = MediaCoverCtx {
        scope,
        cache_enabled: mediacover_cache_enabled(&runtime).await,
    };
    let (detail_map, rf_map) = load_target_detail_and_item_map(
        &runtime,
        entries.iter().map(|e| e.version_target_id),
    )
    .await?;

    let out: Vec<Value> = entries
        .into_iter()
        .map(|e| {
            let utc_date = format_arr_utc_datetime(Some(&e.date))
                .unwrap_or_else(|| format!("{}T00:00:00Z", e.date));
            let tid = e.version_target_id.as_i64();
            if e.media_type == MediaType::Movie {
                if let Some((detail, item)) = detail_map.get(&tid) {
                    let mut movie_json = movie_to_arr_json(detail, item, &rf_map, cover_ctx);
                    if let Some(map) = movie_json.as_object_mut()
                        && !map.contains_key("digitalRelease")
                        && !map.contains_key("physicalRelease")
                        && !map.contains_key("inCinemas")
                    {
                        map.insert("digitalRelease".to_string(), json!(utc_date));
                    }
                    movie_json
                } else {
                    let mut obj = json!({
                        "id": tid,
                        "title": e.title,
                        "hasFile": e.has_file,
                        "monitored": e.monitored,
                        "digitalRelease": utc_date,
                        "images": [],
                        "genres": [],
                        "tags": [],
                        "ratings": {
                            "imdb": { "votes": 0, "value": 0.0, "type": "user" },
                            "tmdb": { "votes": 0, "value": 0.0, "type": "user" },
                        },
                    });
                    if let Some(map) = obj.as_object_mut() {
                        if e.event_kind == "in_cinemas" {
                            map.insert("inCinemas".to_string(), json!(utc_date));
                        } else if e.event_kind == "physical_release" {
                            map.insert("physicalRelease".to_string(), json!(utc_date));
                        }
                    }
                    obj
                }
            } else {
                let ep_id = e.episode_id.map(|id| id.as_i64()).unwrap_or(0);
                let fallback_ep = || {
                    json!({
                        "id": ep_id,
                        "seriesId": tid,
                        "tvdbId": 0,
                        "episodeFileId": 0,
                        "seasonNumber": e.season_number.unwrap_or(0),
                        "episodeNumber": e.episode_number.unwrap_or(0),
                        "title": e.episode_title.clone().unwrap_or_else(|| e.title.clone()),
                        "overview": "",
                        "airDate": e.date,
                        "airDateUtc": utc_date,
                        "hasFile": e.has_file,
                        "monitored": e.monitored,
                    })
                };
                let (mut ep_json, series_json) =
                    if let Some((detail, item)) = detail_map.get(&tid) {
                        let ep = format_single_episode_arr(
                            detail,
                            item,
                            ep_id,
                            include_episode_file,
                            Some(&rf_map),
                        )
                        .unwrap_or_else(fallback_ep);
                        (ep, series_to_arr_json(detail, item, &rf_map, cover_ctx))
                    } else {
                        (
                            fallback_ep(),
                            json!({
                                "id": tid,
                                "title": e.title,
                                "images": [],
                                "genres": [],
                                "tags": [],
                                "seasons": [],
                                "ratings": { "votes": 0, "value": 0.0 },
                            }),
                        )
                    };
                if let Some(map) = ep_json.as_object_mut() {
                    map.entry("airDate".to_string())
                        .or_insert_with(|| json!(e.date));
                    map.entry("airDateUtc".to_string())
                        .or_insert_with(|| json!(utc_date));
                    map.insert("series".to_string(), series_json);
                }
                ep_json
            }
        })
        .collect();
    Ok(Json(Value::Array(out)))
}

async fn format_wanted_records(
    runtime: &AppRuntime,
    scope: ArrScope,
    items: Vec<marquee_core::WantedItemView>,
    is_missing: bool,
    embed: EmbedOptions,
) -> Result<Vec<Value>, ArrError> {
    let cover_ctx = MediaCoverCtx {
        scope,
        cache_enabled: mediacover_cache_enabled(runtime).await,
    };
    let has_file = !is_missing;
    let (detail_map, rf_map) = load_target_detail_and_item_map(
        runtime,
        items.iter().map(|w| w.version_target_id),
    )
    .await?;

    Ok(items
        .into_iter()
        .map(|w| {
            let tid = w.version_target_id.as_i64();
            if w.media_type == MediaType::Movie {
                if let Some((detail, item)) = detail_map.get(&tid) {
                    movie_to_arr_json(detail, item, &rf_map, cover_ctx)
                } else {
                    json!({
                        "id": tid,
                        "title": w.title,
                        "year": w.year.unwrap_or(0),
                        "monitored": true,
                        "hasFile": has_file,
                        "images": [],
                        "genres": [],
                        "tags": [],
                        "ratings": {
                            "imdb": { "votes": 0, "value": 0.0, "type": "user" },
                            "tmdb": { "votes": 0, "value": 0.0, "type": "user" },
                        },
                    })
                }
            } else {
                let ep_id = w.episode_id.map(|e| e.as_i64()).unwrap_or(0);
                let air_date_utc = format_arr_utc_datetime(w.air_date.as_deref());
                let fallback_ep = || {
                    json!({
                        "id": ep_id,
                        "seriesId": tid,
                        "tvdbId": 0,
                        "episodeFileId": 0,
                        "seasonNumber": w.season_number.unwrap_or(0),
                        "episodeNumber": w.episode_number.unwrap_or(0),
                        "title": w.episode_title.clone().unwrap_or_else(|| w.title.clone()),
                        "overview": "",
                        "monitored": true,
                        "hasFile": has_file,
                    })
                };
                let (mut ep_json, series_json) =
                    if let Some((detail, item)) = detail_map.get(&tid) {
                        let ep = format_single_episode_arr(
                            detail,
                            item,
                            ep_id,
                            embed.include_episode_file,
                            Some(&rf_map),
                        )
                        .unwrap_or_else(fallback_ep);
                        (ep, Some(series_to_arr_json(detail, item, &rf_map, cover_ctx)))
                    } else {
                        (fallback_ep(), None)
                    };
                if let Some(map) = ep_json.as_object_mut() {
                    if let Some(ad) = w.air_date {
                        map.entry("airDate".to_string())
                            .or_insert_with(|| json!(ad));
                    }
                    if let Some(utc) = air_date_utc {
                        map.entry("airDateUtc".to_string())
                            .or_insert_with(|| json!(utc));
                    }
                    if embed.include_series
                        && let Some(sj) = series_json
                    {
                        map.insert("series".to_string(), sj);
                    }
                }
                ep_json
            }
        })
        .collect())
}

async fn list_wanted_inner(
    runtime: &AppRuntime,
    scope: ArrScope,
    principal: &AuthPrincipal,
    q: ArrQuery,
    is_missing: bool,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let filter = WantedFilter {
        library_id: scope.library_id(),
        media_type: None,
        media_types: scope_media_types(scope),
        include_unreleased: false,
        page: q.page(),
        page_size: q.page_size(),
    };
    let res = if is_missing {
        runtime.read_models.wanted_missing(filter).await?
    } else {
        runtime.read_models.wanted_cutoff(filter).await?
    };
    let records =
        format_wanted_records(runtime, scope, res.items, is_missing, EmbedOptions::from_query(&q)).await?;
    Ok(Json(arr_page_response(
        &q,
        res.page,
        res.page_size,
        "airDateUtc",
        "descending",
        res.total,
        records,
    )))
}

pub async fn list_wanted_missing(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    list_wanted_inner(&runtime, scope, &principal, q, true).await
}

pub async fn list_wanted_cutoff(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    list_wanted_inner(&runtime, scope, &principal, q, false).await
}
