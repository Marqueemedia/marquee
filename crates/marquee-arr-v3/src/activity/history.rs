//! Arr v3 `/history` and `/history/since` DTO bridge delegating to `AcquisitionService`.
//!
//! Owns translating Arr history query filters (`movieId`, `seriesId`, `episodeId`, `eventType`)
//! and pagination into `marquee-core` history views. Does *not* query SeaORM directly.
//! Invariant: short-circuits inapplicable episode queries on Radarr profiles before paginating.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::extract::State;
use axum::Json;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde_json::{Map, Value, json};

use marquee_core::jobs::target_search_dedup_key;
use marquee_core::{
    ActivityHistoryFilter, ActivityHistoryView, AppRuntime, EnqueueJobRequest, JOB_TARGET_SEARCH,
    PageRequest,
};
use marquee_domain::parser::parse_release_name;
use marquee_domain::{
    ActivityEventType, ActivityHistoryId, EpisodeId, MediaType, QueueClass, VersionTargetId,
};

use crate::media::{
    arr_quality_payload, format_single_episode_arr, load_mediacover_ctx,
    load_scoped_target_and_item, load_target_detail_and_item_map, movie_to_arr_json,
    series_to_arr_json,
};
use crate::{
    ArrAuditContext, ArrError, ArrId, ArrPrincipal, ArrQuery, ArrRequireQueueManage, ArrScope,
    ArrScopeExt,
};

use super::{
    EmbedOptions, arr_page_response, load_target_scope_map_for_ids, scope_media_types,
};

const MAX_HISTORY_FILTER_SCAN_PAGES: u64 = 20;

fn flatten_arr_history_data(h: &ActivityHistoryView) -> (Value, String) {
    let mut out = Map::new();
    let mut external_download_id: Option<String> = None;
    if let Value::Object(map) = &h.details {
        for (k, v) in map {
            let s = match v {
                Value::Null => continue,
                Value::String(s) => s.clone(),
                Value::Bool(b) => b.to_string(),
                Value::Number(n) => n.to_string(),
                other => other.to_string(),
            };
            if k == "external_id" && !s.is_empty() {
                external_download_id = Some(s.clone());
            }
            out.insert(k.clone(), Value::String(s));
        }
    }
    if let Some(ref idx) = h.indexer_name
        && !idx.is_empty()
    {
        out.entry("indexer".to_string())
            .or_insert_with(|| Value::String(idx.clone()));
    }
    if let Some(ref dc) = h.download_client_name
        && !dc.is_empty()
    {
        out.entry("downloadClient".to_string())
            .or_insert_with(|| Value::String(dc.clone()));
        out.entry("downloadClientName".to_string())
            .or_insert_with(|| Value::String(dc.clone()));
    }
    if let Some(proto) = h.protocol {
        out.entry("protocol".to_string())
            .or_insert_with(|| Value::String(proto.as_str().to_string()));
    }
    if let Some(sz) = out.get("size_bytes").cloned() {
        out.entry("size".to_string()).or_insert(sz);
    }
    if let Some(dest) = out.get("destination_path").or_else(|| out.get("imported_path")).cloned() {
        out.entry("importedPath".to_string()).or_insert(dest);
    }
    if let Some(src) = out.get("source_path").or_else(|| out.get("dropped_path")).cloned() {
        out.entry("droppedPath".to_string()).or_insert(src);
    }
    if let Some(err) = out.get("error").or_else(|| out.get("reason")).cloned() {
        out.entry("message".to_string()).or_insert(err);
    }
    if !out.contains_key("releaseGroup")
        && let Some(rg) = parse_release_name(&h.source_title).release_group
    {
        out.insert("releaseGroup".to_string(), Value::String(rg));
    }
    let download_id = external_download_id
        .or_else(|| h.tracked_download_id.map(|t| t.to_string()))
        .unwrap_or_default();
    (Value::Object(out), download_id)
}

fn history_event_type_to_arr(event_type: ActivityEventType, is_movie: bool) -> &'static str {
    match event_type {
        ActivityEventType::Grabbed => "grabbed",
        ActivityEventType::Imported | ActivityEventType::Upgraded => "downloadFolderImported",
        ActivityEventType::Failed
        | ActivityEventType::ImportFailed
        | ActivityEventType::Blocklisted => "downloadFailed",
        ActivityEventType::Deleted => {
            if is_movie {
                "movieFileDeleted"
            } else {
                "episodeFileDeleted"
            }
        }
        ActivityEventType::Relocated => {
            if is_movie {
                "movieFileRenamed"
            } else {
                "episodeFileRenamed"
            }
        }
    }
}

fn parse_event_type_filters(raw_values: &[String]) -> HashSet<ActivityEventType> {
    let mut set = HashSet::new();
    for raw in raw_values {
        match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "grabbed" => {
                set.insert(ActivityEventType::Grabbed);
            }
            "2"
            | "3"
            | "downloadfolderimported"
            | "moviefolderimported"
            | "seriesfolderimported"
            | "imported"
            | "upgraded" => {
                set.insert(ActivityEventType::Imported);
                set.insert(ActivityEventType::Upgraded);
            }
            "4" | "downloadfailed" | "failed" | "import_failed" | "blocklisted" => {
                set.insert(ActivityEventType::Failed);
                set.insert(ActivityEventType::ImportFailed);
                set.insert(ActivityEventType::Blocklisted);
            }
            "5" | "moviefiledeleted" | "episodefiledeleted" | "deleted" => {
                set.insert(ActivityEventType::Deleted);
            }
            "6" | "moviefilerenamed" | "episodefilerenamed" | "relocated" => {
                set.insert(ActivityEventType::Relocated);
            }
            _ => {}
        }
    }
    set
}

fn parse_since_datetime(raw: &str) -> Result<DateTime<Utc>, ArrError> {
    let trimmed = raw.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(dt.with_timezone(&Utc));
    }
    if let Some(date_part) = trimmed.get(..10)
        && let Ok(d) = NaiveDate::parse_from_str(date_part, "%Y-%m-%d")
        && let Some(dt) = d.and_hms_opt(0, 0, 0)
    {
        return Ok(DateTime::<Utc>::from_naive_utc_and_offset(dt, Utc));
    }
    Err(ArrError::bad_request(format!(
        "Invalid 'date' parameter '{raw}'"
    )))
}

async fn format_history_records(
    runtime: &AppRuntime,
    scope: ArrScope,
    items: Vec<ActivityHistoryView>,
    embed: EmbedOptions,
) -> Result<Vec<Value>, ArrError> {
    let fixed_scope_is_movie: Option<bool> = match scope {
        ArrScope::Radarr => Some(true),
        ArrScope::Sonarr => Some(false),
        ArrScope::Library(lib_id) => {
            let lib = runtime.libraries.get(lib_id).await?;
            Some(lib.media_type == MediaType::Movie)
        }
        ArrScope::Unified => None,
    };
    let unified_target_map = if fixed_scope_is_movie.is_none() {
        let target_ids = items
            .iter()
            .filter(|h| h.episode_id.is_none())
            .filter_map(|h| h.version_target_id);
        load_target_scope_map_for_ids(runtime, target_ids).await?
    } else {
        HashMap::new()
    };
    let cover_ctx = load_mediacover_ctx(runtime, scope).await;
    let (detail_map, rf_map) = if embed.any() {
        let tids = items.iter().filter_map(|h| h.version_target_id);
        load_target_detail_and_item_map(runtime, tids).await?
    } else {
        (HashMap::new(), HashMap::new())
    };

    Ok(items
        .into_iter()
        .map(|h| {
            let is_movie = match fixed_scope_is_movie {
                Some(v) => v,
                None => {
                    if h.episode_id.is_some() {
                        false
                    } else if let Some(tid) = h.version_target_id
                        && let Some((_, mt)) = unified_target_map.get(&tid.as_i64())
                    {
                        *mt == MediaType::Movie
                    } else {
                        true
                    }
                }
            };
            let event_type = history_event_type_to_arr(h.event_type, is_movie);
            let tid_opt = h.version_target_id.map(|v| v.as_i64());
            let eid_opt = h.episode_id.map(|e| e.as_i64());
            let (data_obj, download_id) = flatten_arr_history_data(&h);
            let mut obj = json!({
                "id": h.id.as_i64(),
                "sourceTitle": h.source_title,
                "languages": [{ "id": 1, "name": "English" }],
                "quality": arr_quality_payload(h.quality.as_deref()),
                "customFormats": [],
                "customFormatScore": h.custom_format_score.unwrap_or(0),
                "qualityCutoffNotMet": false,
                "date": h.created_at,
                "eventType": event_type,
                "downloadId": download_id,
                "data": data_obj,
            });
            if let Some(map) = obj.as_object_mut() {
                if is_movie {
                    map.insert("movieId".to_string(), json!(tid_opt.unwrap_or(0)));
                } else {
                    map.insert("seriesId".to_string(), json!(tid_opt.unwrap_or(0)));
                    map.insert("episodeId".to_string(), json!(eid_opt.unwrap_or(0)));
                }
                if let Some(tid) = tid_opt
                    && let Some((detail, item)) = detail_map.get(&tid)
                {
                    if is_movie && embed.include_movie {
                        map.insert(
                            "movie".to_string(),
                            movie_to_arr_json(detail, item, &rf_map, &cover_ctx),
                        );
                    }
                    if !is_movie && embed.include_series {
                        map.insert(
                            "series".to_string(),
                            series_to_arr_json(detail, item, &rf_map, &cover_ctx),
                        );
                    }
                    if !is_movie
                        && embed.include_episode
                        && let Some(eid) = eid_opt
                        && let Some(ep) = format_single_episode_arr(
                            detail,
                            item,
                            eid,
                            embed.include_episode_file,
                            Some(&rf_map),
                        )
                    {
                        map.insert("episode".to_string(), ep);
                    }
                }
            }
            obj
        })
        .collect())
}

async fn fetch_filtered_history(
    runtime: &AppRuntime,
    base_filter: ActivityHistoryFilter,
    episode_ids: Option<&HashSet<i64>>,
    event_types: &HashSet<ActivityEventType>,
    download_id: Option<&str>,
    since: Option<DateTime<Utc>>,
) -> Result<Vec<ActivityHistoryView>, ArrError> {
    let mut out = Vec::new();
    for page_num in 1..=MAX_HISTORY_FILTER_SCAN_PAGES {
        let page = runtime
            .acquisition
            .list_activity_history(
                base_filter.clone(),
                PageRequest {
                    page: Some(page_num),
                    page_size: Some(200),
                },
            )
            .await?;
        let mut stop_older = false;
        for h in page.items {
            if let Some(cutoff) = since
                && h.created_at < cutoff
            {
                stop_older = true;
                break;
            }
            if let Some(allow_eps) = episode_ids
                && !h
                    .episode_id
                    .is_some_and(|e| allow_eps.contains(&e.as_i64()))
            {
                continue;
            }
            if !event_types.is_empty() && !event_types.contains(&h.event_type) {
                continue;
            }
            if let Some(dl_id) = download_id
                && !flatten_arr_history_data(&h).1.eq_ignore_ascii_case(dl_id)
            {
                continue;
            }
            out.push(h);
        }
        if stop_older || !page.has_more {
            break;
        }
    }
    Ok(out)
}

fn sort_history_records(records: &mut [Value], q: &ArrQuery) {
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
            "date" => a
                .get("date")
                .and_then(Value::as_str)
                .unwrap_or("")
                .cmp(b.get("date").and_then(Value::as_str).unwrap_or("")),
            "sourcetitle" => a
                .get("sourceTitle")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase()
                .cmp(
                    &b.get("sourceTitle")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_ascii_lowercase(),
                ),
            "eventtype" => a
                .get("eventType")
                .and_then(Value::as_str)
                .unwrap_or("")
                .cmp(b.get("eventType").and_then(Value::as_str).unwrap_or("")),
            "downloadid" => a
                .get("downloadId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .cmp(b.get("downloadId").and_then(Value::as_str).unwrap_or("")),
            _ => std::cmp::Ordering::Equal,
        };
        if asc { ord } else { ord.reverse() }
    });
}

async fn paginate_filtered_history_response(
    runtime: &AppRuntime,
    scope: ArrScope,
    q: &ArrQuery,
    page_num: u64,
    page_size: u64,
    filtered: Vec<ActivityHistoryView>,
    embed: EmbedOptions,
) -> Result<Json<Value>, ArrError> {
    let total = filtered.len() as u64;
    let offset = usize::try_from((page_num - 1).saturating_mul(page_size)).unwrap_or(usize::MAX);
    let slice: Vec<ActivityHistoryView> = filtered
        .into_iter()
        .skip(offset)
        .take(page_size as usize)
        .collect();
    let mut records = format_history_records(runtime, scope, slice, embed).await?;
    sort_history_records(&mut records, q);
    Ok(Json(arr_page_response(
        q,
        page_num,
        page_size,
        "date",
        "descending",
        total,
        records,
    )))
}

pub async fn list_history(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("queue.view")?;
    let movie_id = q.get_i64("movieId").filter(|v| *v > 0);
    let series_id = q.get_i64("seriesId").filter(|v| *v > 0);
    let download_id = q.get_non_empty_str("downloadId").map(str::to_string);
    let mut episode_ids = q.get_i64_set("episodeIds");
    if let Some(eid) = q.get_i64("episodeId").filter(|v| *v > 0) {
        episode_ids.get_or_insert_with(HashSet::new).insert(eid);
    }
    let raw_events = q.get_strings("eventType");
    let event_types = parse_event_type_filters(&raw_events);

    let page_num = q.page().unwrap_or(1).max(1);
    let page_size = q.page_size().unwrap_or(20).clamp(1, 200);
    let empty_page = || {
        Ok(Json(arr_page_response(
            &q,
            page_num,
            page_size,
            "date",
            "descending",
            0,
            Vec::new(),
        )))
    };

    let version_target_id = movie_id.or(series_id).map(VersionTargetId::new);
    let mut media_types = scope_media_types(scope);
    if movie_id.is_some() {
        if !scope.allows_media_type(MediaType::Movie) {
            return empty_page();
        }
        media_types = Some(vec![MediaType::Movie]);
    } else if series_id.is_some() || episode_ids.is_some() {
        if !scope.allows_media_type(MediaType::Series) {
            return empty_page();
        }
        media_types = Some(vec![MediaType::Series, MediaType::Anime]);
    }

    let base_filter = ActivityHistoryFilter {
        version_target_id,
        episode_id: episode_ids
            .as_ref()
            .filter(|s| s.len() == 1)
            .and_then(|s| s.iter().next().copied())
            .map(EpisodeId::new),
        event_type: (event_types.len() == 1).then(|| *event_types.iter().next().unwrap()),
        download_id: download_id.clone(),
        library_id: scope.library_id(),
        media_types,
        ..Default::default()
    };

    let embed = EmbedOptions::from_query(&q);
    let needs_in_memory_filter = episode_ids.as_ref().is_some_and(|s| s.len() > 1)
        || event_types.len() > 1
        || (!raw_events.is_empty() && event_types.is_empty());

    if !needs_in_memory_filter {
        let page = runtime
            .acquisition
            .list_activity_history(
                base_filter.clone(),
                PageRequest {
                    page: q.page(),
                    page_size: q.page_size(),
                },
            )
            .await?;
        if page.total == 0
            && let Some(ref dl_id) = download_id
        {
            // Fall back to bounded scan for historical/pruned rows whose tracked_download_id
            // became NULL while external_id remained inside details_json.
            let filtered = fetch_filtered_history(
                &runtime,
                ActivityHistoryFilter {
                    download_id: None,
                    ..base_filter
                },
                episode_ids.as_ref(),
                &event_types,
                Some(dl_id.as_str()),
                None,
            )
            .await?;
            return paginate_filtered_history_response(
                &runtime, scope, &q, page_num, page_size, filtered, embed,
            )
            .await;
        }
        let mut records = format_history_records(&runtime, scope, page.items, embed).await?;
        sort_history_records(&mut records, &q);
        return Ok(Json(arr_page_response(
            &q,
            page.page,
            page.page_size,
            "date",
            "descending",
            page.total,
            records,
        )));
    }

    if !raw_events.is_empty() && event_types.is_empty() {
        return empty_page();
    }

    let filtered = fetch_filtered_history(
        &runtime,
        ActivityHistoryFilter {
            event_type: None,
            download_id: None,
            ..base_filter
        },
        episode_ids.as_ref(),
        &event_types,
        download_id.as_deref(),
        None,
    )
    .await?;
    paginate_filtered_history_response(&runtime, scope, &q, page_num, page_size, filtered, embed)
        .await
}

pub async fn list_history_since(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("queue.view")?;
    let since = match q.get_non_empty_str("date") {
        Some(raw) => parse_since_datetime(raw)?,
        None => Utc::now() - Duration::days(1),
    };
    let raw_events = q.get_strings("eventType");
    let event_types = parse_event_type_filters(&raw_events);
    if !raw_events.is_empty() && event_types.is_empty() {
        return Ok(Json(Value::Array(Vec::new())));
    }
    let filtered = fetch_filtered_history(
        &runtime,
        ActivityHistoryFilter {
            library_id: scope.library_id(),
            media_types: scope_media_types(scope),
            since: Some(since),
            ..Default::default()
        },
        None,
        &event_types,
        None,
        Some(since),
    )
    .await?;
    let records =
        format_history_records(&runtime, scope, filtered, EmbedOptions::from_query(&q)).await?;
    Ok(Json(Value::Array(records)))
}

pub async fn list_history_movie(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("queue.view")?;
    let movie_id = q
        .get_i64("movieId")
        .filter(|v| *v > 0)
        .ok_or_else(|| ArrError::bad_request("Missing or invalid 'movieId' query parameter"))?;
    let (detail, _) = load_scoped_target_and_item(
        &runtime,
        scope,
        VersionTargetId::new(movie_id),
        true,
        "Movie",
    )
    .await?;
    let raw_events = q.get_strings("eventType");
    let event_types = parse_event_type_filters(&raw_events);
    if !raw_events.is_empty() && event_types.is_empty() {
        return Ok(Json(Value::Array(Vec::new())));
    }
    let filtered = fetch_filtered_history(
        &runtime,
        ActivityHistoryFilter {
            version_target_id: Some(detail.summary.id),
            library_id: Some(detail.summary.library_id),
            media_types: Some(vec![MediaType::Movie]),
            ..Default::default()
        },
        None,
        &event_types,
        None,
        None,
    )
    .await?;
    let records =
        format_history_records(&runtime, scope, filtered, EmbedOptions::from_query(&q)).await?;
    Ok(Json(Value::Array(records)))
}

pub async fn list_history_series(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("queue.view")?;
    let series_id = q
        .get_i64("seriesId")
        .filter(|v| *v > 0)
        .ok_or_else(|| ArrError::bad_request("Missing or invalid 'seriesId' query parameter"))?;
    let (detail, _) = load_scoped_target_and_item(
        &runtime,
        scope,
        VersionTargetId::new(series_id),
        false,
        "Series",
    )
    .await?;
    let season_ep_filter: Option<HashSet<i64>> = q.get_i32("seasonNumber").map(|sn| {
        detail
            .episodes
            .iter()
            .filter(|e| e.season_number == sn)
            .map(|e| e.episode_id.as_i64())
            .collect()
    });
    let raw_events = q.get_strings("eventType");
    let event_types = parse_event_type_filters(&raw_events);
    if !raw_events.is_empty() && event_types.is_empty() {
        return Ok(Json(Value::Array(Vec::new())));
    }
    let filtered = fetch_filtered_history(
        &runtime,
        ActivityHistoryFilter {
            version_target_id: Some(detail.summary.id),
            library_id: Some(detail.summary.library_id),
            media_types: Some(vec![MediaType::Series, MediaType::Anime]),
            ..Default::default()
        },
        season_ep_filter.as_ref(),
        &event_types,
        None,
        None,
    )
    .await?;
    let records =
        format_history_records(&runtime, scope, filtered, EmbedOptions::from_query(&q)).await?;
    Ok(Json(Value::Array(records)))
}

pub async fn mark_history_failed(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireQueueManage(principal): ArrRequireQueueManage,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    let entry = runtime
        .acquisition
        .get_activity_history_entry(ActivityHistoryId::new(id))
        .await?
        .ok_or_else(|| ArrError::not_found(format!("History entry {id} not found")))?;
    if scope != ArrScope::Unified {
        let Some(tid) = entry.version_target_id else {
            return Err(ArrError::not_found(format!(
                "History entry {id} not found"
            )));
        };
        let scope_map = load_target_scope_map_for_ids(&runtime, std::iter::once(tid)).await?;
        let visible = scope_map
            .get(&tid.as_i64())
            .is_some_and(|&(lib_id, mt)| scope.allows_library(lib_id, mt));
        if !visible {
            return Err(ArrError::not_found(format!(
                "History entry {id} not found"
            )));
        }
    }
    let res = runtime
        .acquisition
        .mark_history_failed(ActivityHistoryId::new(id))
        .await?;
    let mut search_job_id = None;
    if let Some(tid) = res.version_target_id {
        let mut payload = json!({
            "version_target_id": tid.as_i64(),
            "arr_scope": scope.scope_tag(),
        });
        if let Some(lib_id) = scope.library_id()
            && let Some(obj) = payload.as_object_mut()
        {
            obj.insert("library_id".to_string(), json!(lib_id.as_i64()));
        }
        match runtime
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: JOB_TARGET_SEARCH.to_string(),
                queue_class: QueueClass::ExternalApi,
                dedup_key: Some(target_search_dedup_key(tid.as_i64())),
                priority: 10,
                payload,
                max_attempts: 1,
                created_by_user_id: Some(principal.user_id),
            })
            .await
        {
            Ok(enqueued) => search_job_id = Some(enqueued.job_id.as_i64()),
            Err(err) => {
                tracing::warn!(
                    history_id = id,
                    version_target_id = tid.as_i64(),
                    error = %err,
                    "arr_v3 failed to enqueue follow-up search job after marking history failed"
                );
            }
        }
    }
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "downloads.history_marked_failed",
            None,
            audit_ctx,
            Some(json!({
                "history_id": id,
                "search_job_id": search_job_id,
                "via": "arr_v3",
                "scope": scope.scope_tag(),
            })),
        )
        .await;
    Ok(Json(json!({})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_event_types_emit_exact_arr_camel_case() {
        assert_eq!(history_event_type_to_arr(ActivityEventType::Grabbed, true), "grabbed");
        assert_eq!(history_event_type_to_arr(ActivityEventType::Imported, true), "downloadFolderImported");
        assert_eq!(history_event_type_to_arr(ActivityEventType::Upgraded, false), "downloadFolderImported");
        assert_eq!(history_event_type_to_arr(ActivityEventType::Failed, true), "downloadFailed");
        assert_eq!(history_event_type_to_arr(ActivityEventType::Deleted, true), "movieFileDeleted");
        assert_eq!(history_event_type_to_arr(ActivityEventType::Deleted, false), "episodeFileDeleted");
        assert_eq!(history_event_type_to_arr(ActivityEventType::Relocated, true), "movieFileRenamed");
        assert_eq!(history_event_type_to_arr(ActivityEventType::Relocated, false), "episodeFileRenamed");
    }

    #[test]
    fn parse_event_type_filters_accepts_arr_strings_and_integers() {
        let s = parse_event_type_filters(&["1".to_string(), "downloadFolderImported".to_string()]);
        assert!(s.contains(&ActivityEventType::Grabbed));
        assert!(s.contains(&ActivityEventType::Imported));
        assert!(s.contains(&ActivityEventType::Upgraded));
        assert!(!s.contains(&ActivityEventType::Deleted));
    }
}
