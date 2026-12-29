//! Arr v3 `/queue`, `/queue/status`, `/queue/details`, `/queue/bulk`, and `/queue/grab/*` handlers.
//!
//! Owns HTTP handlers coordinating live `AcquisitionService::list_queue` entries with pending
//! delayed grabs (`delayed.rs`) and DTO/sorting helpers (`mapping.rs`). Does *not* own CDH polling
//! or download state transitions (`marquee-core::acquisition::cdh`).
//! Invariant: respects `scoped_library_id` filtering and O(N+M) bulk lookup without SeaORM access.

mod delayed;
mod mapping;

pub use delayed::{grab_queue_bulk, grab_queue_item};

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};

use marquee_core::{AppRuntime, QueueEntryView};
use marquee_domain::{LibraryId, MediaType};

use crate::media::{load_mediacover_ctx, load_target_detail_and_item_map};
use crate::{
    ArrAuditContext, ArrError, ArrId, ArrPrincipal, ArrQuery, ArrRequireQueueManage, ArrScope,
    ArrScopeExt,
};

use super::{EmbedOptions, arr_page_response, load_target_scope_map_for_ids};
use delayed::{
    delayed_grab_id_from_queue_id, delayed_grab_to_arr, load_scoped_delayed_grabs,
    load_scoped_pending_delayed_grab,
};
use mapping::{
    ScopedQueueRow, filter_rows_by_query, queue_entry_to_arr, sort_scoped_queue_rows,
    tracked_download_status_and_state,
};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArrQueueBulkDeleteBody {
    #[serde(default)]
    pub ids: Vec<i64>,
}

async fn load_target_scope_map_for_queue(
    runtime: &AppRuntime,
    entries: &[QueueEntryView],
) -> Result<HashMap<i64, (LibraryId, MediaType)>, ArrError> {
    let target_ids = entries
        .iter()
        .filter_map(|e| e.tracked_download.as_ref().and_then(|t| t.version_target_id));
    load_target_scope_map_for_ids(runtime, target_ids).await
}

fn filter_queue_for_scope<'a>(
    entries: &'a [QueueEntryView],
    target_map: &HashMap<i64, (LibraryId, MediaType)>,
    scope: ArrScope,
    include_unknown: bool,
) -> Vec<(&'a QueueEntryView, Option<MediaType>)> {
    let mut out = Vec::new();
    for entry in entries {
        let target_info = entry
            .tracked_download
            .as_ref()
            .and_then(|t| t.version_target_id)
            .and_then(|tid| target_map.get(&tid.as_i64()).copied());
        match (scope, target_info) {
            (_, Some((lib_id, mt))) if scope.allows_library(lib_id, mt) => {
                out.push((entry, Some(mt)));
            }
            (ArrScope::Unified | ArrScope::Radarr | ArrScope::Sonarr, None) if include_unknown => {
                out.push((entry, None));
            }
            _ => {}
        }
    }
    out
}

pub async fn list_queue(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("queue.view")?;
    let include_unknown = q.get_bool("includeUnknownMovieItems").unwrap_or(false)
        || q.get_bool("includeUnknownSeriesItems").unwrap_or(false);
    let movie_ids = q.get_i64_set("movieIds");
    let series_ids = q.get_i64_set("seriesIds");
    let episode_ids = q.get_i64_set("episodeIds");
    let protocol_filter: Vec<String> = q
        .get_strings("protocol")
        .into_iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();

    let all = runtime.acquisition.list_queue().await?;
    let target_map = load_target_scope_map_for_queue(&runtime, &all).await?;
    let delayed = load_scoped_delayed_grabs(&runtime, scope).await?;
    let mut rows: Vec<ScopedQueueRow<'_>> =
        filter_queue_for_scope(&all, &target_map, scope, include_unknown)
            .into_iter()
            .map(|(e, mt)| ScopedQueueRow::Live(e, mt))
            .chain(
                delayed
                    .iter()
                    .map(|(d, mt)| ScopedQueueRow::Delayed(d, *mt)),
            )
            .collect();
    filter_rows_by_query(
        &mut rows,
        &movie_ids,
        &series_ids,
        &episode_ids,
        &protocol_filter,
    );
    sort_scoped_queue_rows(&mut rows, &q);

    let can_view_library = principal.has_permission("library.view");
    let embed = EmbedOptions::from_query(&q).gated(can_view_library);
    let total = rows.len() as u64;
    let page = q.page().unwrap_or(1).max(1);
    let page_size = q.page_size().unwrap_or(20).clamp(1, 200);
    let offset = usize::try_from((page - 1).saturating_mul(page_size)).unwrap_or(usize::MAX);
    let page_slice: Vec<ScopedQueueRow<'_>> = rows
        .into_iter()
        .skip(offset)
        .take(page_size as usize)
        .collect();
    let needs_series_meta = page_slice.iter().any(|r| match r {
        ScopedQueueRow::Live(_, mt) => matches!(mt, Some(MediaType::Series | MediaType::Anime)),
        ScopedQueueRow::Delayed(_, mt) => matches!(mt, MediaType::Series | MediaType::Anime),
    });
    let (detail_map, rf_map) = if embed.any() || needs_series_meta {
        let tids = page_slice
            .iter()
            .filter_map(ScopedQueueRow::version_target_id);
        load_target_detail_and_item_map(&runtime, tids).await?
    } else {
        (HashMap::new(), HashMap::new())
    };
    let cover_ctx = load_mediacover_ctx(&runtime, scope).await;
    let records: Vec<Value> = page_slice
        .into_iter()
        .map(|row| {
            let mut rec = match row {
                ScopedQueueRow::Live(entry, mt) => {
                    queue_entry_to_arr(entry, mt, embed, &detail_map, &rf_map, &cover_ctx)
                }
                ScopedQueueRow::Delayed(d, mt) => {
                    delayed_grab_to_arr(d, mt, embed, &detail_map, &rf_map, &cover_ctx)
                }
            };
            if !can_view_library
                && let Some(map) = rec.as_object_mut()
            {
                map.remove("outputPath");
            }
            rec
        })
        .collect();
    Ok(Json(arr_page_response(
        &q,
        page,
        page_size,
        "timeleft",
        "ascending",
        total,
        records,
    )))
}

pub async fn delete_queue_item(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireQueueManage(principal): ArrRequireQueueManage,
    ArrId(id): ArrId,
    q: ArrQuery,
) -> Result<StatusCode, ArrError> {
    if let Some(delayed_id) = delayed_grab_id_from_queue_id(id) {
        if load_scoped_pending_delayed_grab(&runtime, scope, delayed_id)
            .await?
            .is_none()
        {
            return Err(ArrError::not_found(format!("Queue item {id} not found")));
        }
        runtime.acquisition.cancel_delayed_grab(delayed_id).await?;
        let _ = runtime
            .auth
            .record_audit(
                Some(principal.user_id),
                "queue.delayed_grab_cancelled",
                None,
                audit_ctx,
                Some(json!({
                    "pending_grab_id": delayed_id.as_i64(),
                    "via": "arr_v3",
                    "scope": scope.scope_tag(),
                })),
            )
            .await;
        return Ok(StatusCode::OK);
    }

    let remove_from_client = q.get_bool("removeFromClient").unwrap_or(true);
    let blocklist = q.get_bool("blocklist").unwrap_or(false);
    let all = runtime.acquisition.list_queue().await?;
    let target_map = load_target_scope_map_for_queue(&runtime, &all).await?;
    let scoped = filter_queue_for_scope(&all, &target_map, scope, false);
    let (entry, _) = scoped
        .into_iter()
        .find(|(e, _)| {
            e.tracked_download
                .as_ref()
                .is_some_and(|td| td.id.as_i64() == id)
        })
        .ok_or_else(|| ArrError::not_found(format!("Queue item {id} not found")))?;
    let td = entry
        .tracked_download
        .as_ref()
        .ok_or_else(|| ArrError::not_found(format!("Queue item {id} not found")))?;
    runtime
        .acquisition
        .remove_tracked_queue_item_with_client_control(
            td.id,
            td.client_id,
            &entry.item.external_id,
            remove_from_client,
            remove_from_client,
            blocklist,
        )
        .await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "queue.item_removed",
            None,
            audit_ctx,
            Some(json!({
                "tracked_download_id": id,
                "client_id": td.client_id.as_i64(),
                "remove_from_client": remove_from_client,
                "blocklist": blocklist,
                "via": "arr_v3",
                "scope": scope.scope_tag(),
            })),
        )
        .await;
    Ok(StatusCode::OK)
}

pub async fn delete_queue_bulk(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireQueueManage(principal): ArrRequireQueueManage,
    q: ArrQuery,
    Json(body): Json<ArrQueueBulkDeleteBody>,
) -> Result<StatusCode, ArrError> {
    let remove_from_client = q.get_bool("removeFromClient").unwrap_or(true);
    let blocklist = q.get_bool("blocklist").unwrap_or(false);
    if body.ids.is_empty() {
        return Err(ArrError::bad_request("ids must not be empty"));
    }
    if body.ids.len() > 200 {
        return Err(ArrError::bad_request("ids cannot exceed 200 entries"));
    }
    if body.ids.iter().any(|&id| id <= 0) {
        return Err(ArrError::bad_request("ids entries must be positive integers"));
    }
    let all = runtime.acquisition.list_queue().await?;
    let target_map = load_target_scope_map_for_queue(&runtime, &all).await?;
    let scoped = filter_queue_for_scope(&all, &target_map, scope, false);
    let scoped_by_id: HashMap<i64, &QueueEntryView> = scoped
        .into_iter()
        .filter_map(|(entry, _)| {
            entry
                .tracked_download
                .as_ref()
                .map(|td| (td.id.as_i64(), entry))
        })
        .collect();
    let delayed_scoped_ids: HashSet<i64> = if body
        .ids
        .iter()
        .any(|&id| delayed_grab_id_from_queue_id(id).is_some())
    {
        load_scoped_delayed_grabs(&runtime, scope)
            .await?
            .into_iter()
            .map(|(d, _)| d.id.as_i64())
            .collect()
    } else {
        HashSet::new()
    };
    let mut seen_ids = HashSet::with_capacity(body.ids.len());
    let mut to_remove = Vec::with_capacity(body.ids.len());
    for id in body.ids {
        if let Some(delayed_id) = delayed_grab_id_from_queue_id(id) {
            if !delayed_scoped_ids.contains(&delayed_id.as_i64()) {
                return Err(ArrError::not_found(format!("Queue item {id} not found")));
            }
        } else if !scoped_by_id.contains_key(&id) {
            return Err(ArrError::not_found(format!("Queue item {id} not found")));
        }
        if seen_ids.insert(id) {
            to_remove.push(id);
        }
    }
    let mut removed = 0usize;
    let mut first_err: Option<ArrError> = None;
    for id in to_remove {
        if let Some(delayed_id) = delayed_grab_id_from_queue_id(id) {
            match runtime.acquisition.cancel_delayed_grab(delayed_id).await {
                Ok(_) => removed += 1,
                Err(err) => {
                    first_err = Some(err.into());
                    break;
                }
            }
            continue;
        }
        if let Some(entry) = scoped_by_id.get(&id)
            && let Some(td) = entry.tracked_download.as_ref()
        {
            match runtime
                .acquisition
                .remove_tracked_queue_item_with_client_control(
                    td.id,
                    td.client_id,
                    &entry.item.external_id,
                    remove_from_client,
                    remove_from_client,
                    blocklist,
                )
                .await
            {
                Ok(_) => removed += 1,
                Err(err) => {
                    first_err = Some(err.into());
                    break;
                }
            }
        }
    }
    if removed > 0 {
        let _ = runtime
            .auth
            .record_audit(
                Some(principal.user_id),
                "queue.bulk_removed",
                None,
                audit_ctx,
                Some(json!({
                    "removed": removed,
                    "partial": first_err.is_some(),
                    "remove_from_client": remove_from_client,
                    "blocklist": blocklist,
                    "via": "arr_v3",
                    "scope": scope.scope_tag(),
                })),
            )
            .await;
    }
    if let Some(err) = first_err {
        return Err(err);
    }
    Ok(StatusCode::OK)
}

pub async fn queue_details(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("queue.view")?;
    let movie_ids = q.get_i64("movieId").map(|id| HashSet::from([id]));
    let series_ids = q.get_i64("seriesId").map(|id| HashSet::from([id]));
    let episode_ids = q.get_i64_set("episodeIds");

    let all = runtime.acquisition.list_queue().await?;
    let target_map = load_target_scope_map_for_queue(&runtime, &all).await?;
    let delayed = load_scoped_delayed_grabs(&runtime, scope).await?;
    let mut rows: Vec<ScopedQueueRow<'_>> =
        filter_queue_for_scope(&all, &target_map, scope, false)
            .into_iter()
            .map(|(e, mt)| ScopedQueueRow::Live(e, mt))
            .chain(
                delayed
                    .iter()
                    .map(|(d, mt)| ScopedQueueRow::Delayed(d, *mt)),
            )
            .collect();
    filter_rows_by_query(&mut rows, &movie_ids, &series_ids, &episode_ids, &[]);
    let can_view_library = principal.has_permission("library.view");
    let embed = EmbedOptions::from_query(&q).gated(can_view_library);
    let needs_series_meta = rows.iter().any(|r| match r {
        ScopedQueueRow::Live(_, mt) => matches!(mt, Some(MediaType::Series | MediaType::Anime)),
        ScopedQueueRow::Delayed(_, mt) => matches!(mt, MediaType::Series | MediaType::Anime),
    });
    let (detail_map, rf_map) = if embed.any() || needs_series_meta {
        let tids = rows.iter().filter_map(ScopedQueueRow::version_target_id);
        load_target_detail_and_item_map(&runtime, tids).await?
    } else {
        (HashMap::new(), HashMap::new())
    };
    let cover_ctx = load_mediacover_ctx(&runtime, scope).await;
    Ok(Json(Value::Array(
        rows.into_iter()
            .map(|row| {
                let mut rec = match row {
                    ScopedQueueRow::Live(entry, mt) => {
                        queue_entry_to_arr(entry, mt, embed, &detail_map, &rf_map, &cover_ctx)
                    }
                    ScopedQueueRow::Delayed(d, mt) => {
                        delayed_grab_to_arr(d, mt, embed, &detail_map, &rf_map, &cover_ctx)
                    }
                };
                if !can_view_library
                    && let Some(map) = rec.as_object_mut()
                {
                    map.remove("outputPath");
                }
                rec
            })
            .collect(),
    )))
}

pub async fn queue_status(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("queue.view")?;
    let all = runtime.acquisition.list_queue().await?;
    let target_map = load_target_scope_map_for_queue(&runtime, &all).await?;
    let scoped = filter_queue_for_scope(&all, &target_map, scope, false);
    let delayed_count = load_scoped_delayed_grabs(&runtime, scope).await?.len();
    let total = scoped.len() + delayed_count;
    let mut errors = 0usize;
    let mut warnings = 0usize;
    for (entry, _) in &scoped {
        match tracked_download_status_and_state(entry).0 {
            "error" => errors += 1,
            "warning" => warnings += 1,
            _ => {}
        }
    }
    let unknown_entries: Vec<&QueueEntryView> = all
        .iter()
        .filter(|e| {
            e.tracked_download
                .as_ref()
                .and_then(|t| t.version_target_id)
                .is_none()
        })
        .collect();
    let unknown_count = if matches!(scope, ArrScope::Library(_)) {
        0
    } else {
        unknown_entries.len()
    };
    let unknown_errors = unknown_count > 0
        && unknown_entries
            .iter()
            .any(|e| tracked_download_status_and_state(e).0 == "error");
    let unknown_warnings = unknown_count > 0
        && unknown_entries
            .iter()
            .any(|e| tracked_download_status_and_state(e).0 == "warning");

    Ok(Json(json!({
        "totalCount": total,
        "count": total,
        "unknownCount": unknown_count,
        "errors": errors > 0,
        "warnings": warnings > 0,
        "unknownErrors": unknown_errors,
        "unknownWarnings": unknown_warnings,
    })))
}

#[cfg(test)]
mod tests {
    use super::delayed::{DELAYED_QUEUE_ID_OFFSET, SYNTHETIC_QUEUE_ID_BASE};
    use super::mapping::{format_timeleft, normalize_arr_queue_status, synthetic_queue_id};
    use super::*;

    #[test]
    fn format_timeleft_and_queue_id_ranges_are_disjoint() {
        assert_eq!(format_timeleft(None), None);
        assert_eq!(format_timeleft(Some(-10)), None);
        assert_eq!(format_timeleft(Some(3661)).as_deref(), Some("01:01:01"));
        assert_eq!(format_timeleft(Some(90061)).as_deref(), Some("1.01:01:01"));

        let id1 = synthetic_queue_id("1", "abc123");
        let id2 = synthetic_queue_id("1", "abc123");
        let id3 = synthetic_queue_id("1", "def456");
        assert!(id1 >= SYNTHETIC_QUEUE_ID_BASE);
        assert!(id1 < i32::MAX as i64);
        assert_eq!(id1, id2);
        assert_ne!(id1, id3);

        assert_eq!(
            delayed_grab_id_from_queue_id(DELAYED_QUEUE_ID_OFFSET + 7).map(|id| id.as_i64()),
            Some(7)
        );
        assert!(delayed_grab_id_from_queue_id(7).is_none());
        assert!(delayed_grab_id_from_queue_id(id1).is_none());
    }

    #[test]
    fn queue_status_normalization_matches_arr_v3_enum() {
        assert_eq!(normalize_arr_queue_status("seeding"), "completed");
        assert_eq!(normalize_arr_queue_status("moving"), "downloading");
        assert_eq!(normalize_arr_queue_status("verifying"), "downloading");
        assert_eq!(normalize_arr_queue_status("checking"), "downloading");
        assert_eq!(normalize_arr_queue_status("stalled"), "queued");
        assert_eq!(normalize_arr_queue_status("error"), "failed");
    }
}
