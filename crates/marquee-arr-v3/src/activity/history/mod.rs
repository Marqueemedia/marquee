//! Arr v3 `/history` and `/history/since` DTO bridge delegating to `AcquisitionService`.
//!
//! Owns translating Arr history query filters (`movieId`, `seriesId`, `episodeId`, `eventType`)
//! and pagination into `marquee-core` history views. Delegates record formatting and sorting to
//! `history::mapping`. Does *not* query SeaORM directly.
//! Invariant: short-circuits inapplicable episode queries on Radarr profiles before paginating.

mod mapping;

use std::collections::HashSet;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};

use marquee_core::jobs::target_search_scoped_dedup_key;
use marquee_core::{
    ActivityHistoryFilter, ActivityHistorySortKey, ActivityHistoryView, AppRuntime,
    EnqueueJobRequest, JOB_TARGET_SEARCH, PageRequest, SortDirection,
};
use marquee_domain::{
    ActivityHistoryId, EpisodeId, MediaType, QueueClass, VersionTargetId,
};

use crate::media::load_scoped_target_and_item;
use crate::{
    ArrAuditContext, ArrError, ArrId, ArrPrincipal, ArrQuery, ArrRequireQueueManage, ArrScope,
    ArrScopeExt,
};

use super::{EmbedOptions, arr_page_response, load_target_scope_map_for_ids, scope_media_types};
use mapping::{
    flatten_arr_history_data, format_history_records, parse_event_type_filters,
    parse_since_datetime, sort_history_records,
};

const MAX_HISTORY_FILTER_SCAN_PAGES: u64 = 20;

async fn scope_is_movie(runtime: &AppRuntime, scope: ArrScope) -> Result<Option<bool>, ArrError> {
    match scope {
        ArrScope::Radarr => Ok(Some(true)),
        ArrScope::Sonarr => Ok(Some(false)),
        ArrScope::Library(lib_id) => {
            let lib = runtime.libraries.get(lib_id).await?;
            Ok(Some(lib.media_type == MediaType::Movie))
        }
        ArrScope::Unified => Ok(None),
    }
}

fn parse_history_sort(q: &ArrQuery) -> (ActivityHistorySortKey, SortDirection) {
    let sort_key = match q.sort_key().map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("sourcetitle") => ActivityHistorySortKey::SourceTitle,
        Some("eventtype") => ActivityHistorySortKey::EventType,
        Some("downloadid") => ActivityHistorySortKey::DownloadId,
        _ => ActivityHistorySortKey::Date,
    };
    let sort_direction = match q
        .sort_direction()
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("ascending" | "asc") => SortDirection::Asc,
        _ => SortDirection::Desc,
    };
    (sort_key, sort_direction)
}

async fn fetch_filtered_history(
    runtime: &AppRuntime,
    base_filter: ActivityHistoryFilter,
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

#[allow(clippy::too_many_arguments)]
async fn paginate_filtered_history_response(
    runtime: &AppRuntime,
    scope: ArrScope,
    q: &ArrQuery,
    page_num: u64,
    page_size: u64,
    filtered: Vec<ActivityHistoryView>,
    embed: EmbedOptions,
    allow_paths: bool,
    queried_episode_ids: Option<&HashSet<i64>>,
) -> Result<Json<Value>, ArrError> {
    let total = filtered.len() as u64;
    let mut records = format_history_records(
        runtime,
        scope,
        filtered,
        embed,
        allow_paths,
        queried_episode_ids,
    )
    .await?;
    sort_history_records(&mut records, q);
    let offset = usize::try_from((page_num - 1).saturating_mul(page_size)).unwrap_or(usize::MAX);
    let page_records: Vec<Value> = records
        .into_iter()
        .skip(offset)
        .take(page_size as usize)
        .collect();
    Ok(Json(arr_page_response(
        q,
        page_num,
        page_size,
        "date",
        "descending",
        total,
        page_records,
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
    let is_movie_scope = if movie_id.is_some() {
        Some(true)
    } else if series_id.is_some() || episode_ids.is_some() {
        Some(false)
    } else {
        scope_is_movie(&runtime, scope).await?
    };
    let raw_events = q.get_strings("eventType");
    let event_types = parse_event_type_filters(&raw_events, is_movie_scope);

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

    if !raw_events.is_empty() && event_types.is_empty() {
        return empty_page();
    }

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

    let (sort_key, sort_direction) = parse_history_sort(&q);
    let base_filter = ActivityHistoryFilter {
        version_target_id,
        episode_ids: episode_ids
            .as_ref()
            .map(|s| s.iter().copied().map(EpisodeId::new).collect()),
        event_types: (!event_types.is_empty()).then(|| event_types.iter().copied().collect()),
        download_id: download_id.clone(),
        library_id: scope.library_id(),
        media_types,
        sort_key,
        sort_direction,
        ..Default::default()
    };

    let can_view_library = principal.has_permission("library.view");
    let embed = EmbedOptions::from_query(&q).gated(can_view_library);
    let page = runtime
        .acquisition
        .list_activity_history(
            base_filter.clone(),
            PageRequest {
                page: Some(page_num),
                page_size: Some(page_size),
            },
        )
        .await?;
    if page.total == 0
        && let Some(ref dl_id) = download_id
    {
        // Fall back to bounded scan for historical/pruned rows whose tracked_download_id
        // became NULL while external_id remained inside details_json. Always scan newest-first
        // so caller sortKey/sortDirection cannot skip recent pruned rows.
        let filtered = fetch_filtered_history(
            &runtime,
            ActivityHistoryFilter {
                download_id: None,
                sort_key: ActivityHistorySortKey::Date,
                sort_direction: SortDirection::Desc,
                ..base_filter
            },
            Some(dl_id.as_str()),
            None,
        )
        .await?;
        return paginate_filtered_history_response(
            &runtime,
            scope,
            &q,
            page_num,
            page_size,
            filtered,
            embed,
            can_view_library,
            episode_ids.as_ref(),
        )
        .await;
    }
    let records = format_history_records(
        &runtime,
        scope,
        page.items,
        embed,
        can_view_library,
        episode_ids.as_ref(),
    )
    .await?;
    Ok(Json(arr_page_response(
        &q,
        page.page,
        page.page_size,
        "date",
        "descending",
        page.total,
        records,
    )))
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
    let is_movie_scope = scope_is_movie(&runtime, scope).await?;
    let raw_events = q.get_strings("eventType");
    let event_types = parse_event_type_filters(&raw_events, is_movie_scope);
    if !raw_events.is_empty() && event_types.is_empty() {
        return Ok(Json(Value::Array(Vec::new())));
    }
    let filtered = fetch_filtered_history(
        &runtime,
        ActivityHistoryFilter {
            library_id: scope.library_id(),
            media_types: scope_media_types(scope),
            event_types: (!event_types.is_empty()).then(|| event_types.iter().copied().collect()),
            since: Some(since),
            ..Default::default()
        },
        None,
        Some(since),
    )
    .await?;
    let can_view_library = principal.has_permission("library.view");
    let embed = EmbedOptions::from_query(&q).gated(can_view_library);
    let records =
        format_history_records(&runtime, scope, filtered, embed, can_view_library, None).await?;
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
    let event_types = parse_event_type_filters(&raw_events, Some(true));
    if !raw_events.is_empty() && event_types.is_empty() {
        return Ok(Json(Value::Array(Vec::new())));
    }
    let filtered = fetch_filtered_history(
        &runtime,
        ActivityHistoryFilter {
            version_target_id: Some(detail.summary.id),
            library_id: Some(detail.summary.library_id),
            media_types: Some(vec![MediaType::Movie]),
            event_types: (!event_types.is_empty()).then(|| event_types.iter().copied().collect()),
            ..Default::default()
        },
        None,
        None,
    )
    .await?;
    let can_view_library = principal.has_permission("library.view");
    let embed = EmbedOptions::from_query(&q).gated(can_view_library);
    let records =
        format_history_records(&runtime, scope, filtered, embed, can_view_library, None).await?;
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
    if season_ep_filter.as_ref().is_some_and(HashSet::is_empty) {
        return Ok(Json(Value::Array(Vec::new())));
    }
    let raw_events = q.get_strings("eventType");
    let event_types = parse_event_type_filters(&raw_events, Some(false));
    if !raw_events.is_empty() && event_types.is_empty() {
        return Ok(Json(Value::Array(Vec::new())));
    }
    let filtered = fetch_filtered_history(
        &runtime,
        ActivityHistoryFilter {
            version_target_id: Some(detail.summary.id),
            library_id: Some(detail.summary.library_id),
            media_types: Some(vec![MediaType::Series, MediaType::Anime]),
            episode_ids: season_ep_filter
                .as_ref()
                .map(|s| s.iter().copied().map(EpisodeId::new).collect()),
            event_types: (!event_types.is_empty()).then(|| event_types.iter().copied().collect()),
            ..Default::default()
        },
        None,
        None,
    )
    .await?;
    let can_view_library = principal.has_permission("library.view");
    let embed = EmbedOptions::from_query(&q).gated(can_view_library);
    let records = format_history_records(
        &runtime,
        scope,
        filtered,
        embed,
        can_view_library,
        season_ep_filter.as_ref(),
    )
    .await?;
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
        if let Some(obj) = payload.as_object_mut() {
            if let Some(s) = res.season_number {
                obj.insert("season".to_string(), json!(s));
            }
            if let Some(e) = res.episode_number {
                obj.insert("episode".to_string(), json!(e));
            }
            if let Some(lib_id) = scope.library_id() {
                obj.insert("library_id".to_string(), json!(lib_id.as_i64()));
            }
        }
        match runtime
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: JOB_TARGET_SEARCH.to_string(),
                queue_class: QueueClass::ExternalApi,
                dedup_key: Some(target_search_scoped_dedup_key(
                    tid.as_i64(),
                    res.season_number,
                    res.episode_number,
                )),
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
    use super::mapping::history_event_type_to_arr;
    use super::*;
    use marquee_domain::ActivityEventType;

    #[test]
    fn history_event_types_emit_exact_arr_camel_case() {
        assert_eq!(
            history_event_type_to_arr(ActivityEventType::Grabbed, true),
            "grabbed"
        );
        assert_eq!(
            history_event_type_to_arr(ActivityEventType::Imported, true),
            "downloadFolderImported"
        );
        assert_eq!(
            history_event_type_to_arr(ActivityEventType::Upgraded, false),
            "downloadFolderImported"
        );
        assert_eq!(
            history_event_type_to_arr(ActivityEventType::Failed, true),
            "downloadFailed"
        );
        assert_eq!(
            history_event_type_to_arr(ActivityEventType::Deleted, true),
            "movieFileDeleted"
        );
        assert_eq!(
            history_event_type_to_arr(ActivityEventType::Deleted, false),
            "episodeFileDeleted"
        );
        assert_eq!(
            history_event_type_to_arr(ActivityEventType::Relocated, true),
            "movieFileRenamed"
        );
        assert_eq!(
            history_event_type_to_arr(ActivityEventType::Relocated, false),
            "episodeFileRenamed"
        );
    }

    #[test]
    fn parse_event_type_filters_accepts_arr_strings_and_scope_aware_integers() {
        let s = parse_event_type_filters(
            &["1".to_string(), "downloadFolderImported".to_string()],
            Some(false),
        );
        assert!(s.contains(&ActivityEventType::Grabbed));
        assert!(s.contains(&ActivityEventType::Imported));
        assert!(s.contains(&ActivityEventType::Upgraded));
        assert!(!s.contains(&ActivityEventType::Deleted));

        // Radarr integer mapping: 6=MovieFileDeleted, 7=MovieFolderImported, 8=MovieFileRenamed.
        let r6 = parse_event_type_filters(&["6".to_string()], Some(true));
        assert_eq!(r6, HashSet::from([ActivityEventType::Deleted]));
        let r7 = parse_event_type_filters(&["7".to_string()], Some(true));
        assert_eq!(
            r7,
            HashSet::from([ActivityEventType::Imported, ActivityEventType::Upgraded])
        );
        let r8 = parse_event_type_filters(&["8".to_string()], Some(true));
        assert_eq!(r8, HashSet::from([ActivityEventType::Relocated]));

        // Sonarr integer mapping: 5=EpisodeFileDeleted, 6=EpisodeFileRenamed.
        let s5 = parse_event_type_filters(&["5".to_string()], Some(false));
        assert_eq!(s5, HashSet::from([ActivityEventType::Deleted]));
        let s6 = parse_event_type_filters(&["6".to_string()], Some(false));
        assert_eq!(s6, HashSet::from([ActivityEventType::Relocated]));
    }
}
