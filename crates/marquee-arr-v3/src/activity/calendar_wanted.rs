//! Arr v3 `/calendar`, `/wanted/missing`, and `/wanted/cutoff` handlers.
//!
//! Owns projecting `ReadModelService` calendar and wanted read models into Radarr/Sonarr v3 DTOs
//! with shared pagination (`list_wanted_inner`). Does *not* own SQL read models (`marquee-core`).
//! Invariant: read-only `GET` handlers respecting `scoped_library_id`; zero direct SeaORM queries.

use std::collections::HashSet;
use std::sync::Arc;

use axum::extract::State;
use axum::Json;
use chrono::{Duration, NaiveDate, Utc};
use serde_json::{Value, json};

use marquee_core::{AppRuntime, AuthPrincipal, WantedFilter};
use marquee_domain::MediaType;

use crate::media::{
    format_arr_utc_datetime, format_single_episode_arr, load_mediacover_ctx,
    load_target_detail_and_item_map, movie_to_arr_json, series_to_arr_json,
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
    let can_library = principal.has_permission("library.view");
    let can_queue = principal.has_permission("queue.view");
    if !can_library && q.has_key("tags") {
        return Err(ArrError::forbidden(
            "Filtering calendar by tags requires library.view permission",
        ));
    }
    let today = Utc::now().date_naive();
    let start = parse_arr_date(q.get_str("start"), today);
    let end = parse_arr_date(q.get_str("end"), start + Duration::days(30));
    let unmonitored = q.get_bool("unmonitored").unwrap_or(false);
    let include_episode_file = can_library && q.get_bool("includeEpisodeFile").unwrap_or(false);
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

    let (cover_ctx, detail_map, rf_map) = if can_library {
        let cover_ctx = load_mediacover_ctx(&runtime, scope).await;
        let (detail_map, rf_map) = load_target_detail_and_item_map(
            &runtime,
            entries.iter().map(|e| e.version_target_id),
        )
        .await?;
        (Some(cover_ctx), detail_map, rf_map)
    } else {
        (None, std::collections::HashMap::new(), std::collections::HashMap::new())
    };
    let grabbed_eps = if can_queue {
        let episodic_tids: Vec<_> = entries
            .iter()
            .filter(|e| e.media_type != MediaType::Movie)
            .map(|e| e.version_target_id)
            .collect();
        runtime
            .acquisition
            .active_grabbed_episodes_for_targets(&episodic_tids)
            .await
            .ok()
    } else {
        None
    };
    let tags_filter = q.get_i64_set("tags");
    let mut seen_movie_targets: HashSet<i64> = HashSet::new();

    let out: Vec<Value> = entries
        .into_iter()
        .filter_map(|e| {
            let utc_date = format_arr_utc_datetime(Some(&e.date))
                .unwrap_or_else(|| format!("{}T00:00:00Z", e.date));
            let tid = e.version_target_id.as_i64();
            if let Some(ref req_tags) = tags_filter {
                let matches_tag = detail_map.get(&tid).is_some_and(|(detail, _)| {
                    detail
                        .summary
                        .tag_ids
                        .iter()
                        .any(|t| req_tags.contains(&t.as_i64()))
                });
                if !matches_tag {
                    return None;
                }
            }
            if e.media_type == MediaType::Movie {
                if !seen_movie_targets.insert(tid) {
                    return None;
                }
                if let (Some(cover_ctx), Some((detail, item))) =
                    (cover_ctx.as_ref(), detail_map.get(&tid))
                {
                    let mut movie_json = movie_to_arr_json(detail, item, &rf_map, cover_ctx);
                    if let Some(map) = movie_json.as_object_mut()
                        && !map.contains_key("digitalRelease")
                        && !map.contains_key("physicalRelease")
                        && !map.contains_key("inCinemas")
                    {
                        map.insert("digitalRelease".to_string(), json!(utc_date));
                    }
                    Some(movie_json)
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
                    Some(obj)
                }
            } else {
                let ep_id = e.episode_id.map(|id| id.as_i64()).unwrap_or(0);
                let is_grabbed = grabbed_eps
                    .as_ref()
                    .is_some_and(|g| g.contains(&(tid, ep_id)));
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
                        "grabbed": is_grabbed,
                        "hasFile": e.has_file,
                        "monitored": e.monitored,
                    })
                };
                let (mut ep_json, series_json) =
                    if let (Some(cover_ctx), Some((detail, item))) =
                        (cover_ctx.as_ref(), detail_map.get(&tid))
                    {
                        let ep = format_single_episode_arr(
                            detail,
                            item,
                            ep_id,
                            include_episode_file,
                            Some(&rf_map),
                            grabbed_eps.as_ref(),
                            cover_ctx.ruleset.as_deref(),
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
                Some(ep_json)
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
    let cover_ctx = load_mediacover_ctx(runtime, scope).await;
    let has_file = !is_missing;
    let (detail_map, rf_map) = load_target_detail_and_item_map(
        runtime,
        items.iter().map(|w| w.version_target_id),
    )
    .await?;
    let episodic_tids: Vec<_> = items
        .iter()
        .filter(|w| w.media_type != MediaType::Movie)
        .map(|w| w.version_target_id)
        .collect();
    let grabbed_eps = runtime
        .acquisition
        .active_grabbed_episodes_for_targets(&episodic_tids)
        .await
        .ok();

    Ok(items
        .into_iter()
        .map(|w| {
            let tid = w.version_target_id.as_i64();
            if w.media_type == MediaType::Movie {
                if let Some((detail, item)) = detail_map.get(&tid) {
                    movie_to_arr_json(detail, item, &rf_map, &cover_ctx)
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
                let is_grabbed = grabbed_eps
                    .as_ref()
                    .is_some_and(|g| g.contains(&(tid, ep_id)));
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
                        "grabbed": is_grabbed,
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
                            grabbed_eps.as_ref(),
                            cover_ctx.ruleset.as_deref(),
                        )
                        .unwrap_or_else(fallback_ep);
                        (ep, Some(series_to_arr_json(detail, item, &rf_map, &cover_ctx)))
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

fn sort_wanted_records(records: &mut [Value], q: &ArrQuery) {
    let key = q
        .sort_key()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if key.is_empty() {
        return;
    }
    let asc = matches!(
        q.sort_direction()
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("ascending" | "asc")
    );
    records.sort_by(|a, b| {
        let ord = match key.as_str() {
            "airdateutc" | "airdate" => a
                .get("airDateUtc")
                .or_else(|| a.get("airDate"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .cmp(
                    b.get("airDateUtc")
                        .or_else(|| b.get("airDate"))
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                ),
            "title" | "sorttitle" | "series.sorttitle" => a
                .get("sortTitle")
                .or_else(|| a.get("title"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase()
                .cmp(
                    &b.get("sortTitle")
                        .or_else(|| b.get("title"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_ascii_lowercase(),
                ),
            "year" => a
                .get("year")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .cmp(&b.get("year").and_then(Value::as_i64).unwrap_or(0)),
            "status" => a
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("")
                .cmp(b.get("status").and_then(Value::as_str).unwrap_or("")),
            _ => std::cmp::Ordering::Equal,
        };
        if asc { ord } else { ord.reverse() }
    });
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
    let mut records = format_wanted_records(
        runtime,
        scope,
        res.items,
        is_missing,
        EmbedOptions::from_query(&q),
    )
    .await?;
    sort_wanted_records(&mut records, &q);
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
