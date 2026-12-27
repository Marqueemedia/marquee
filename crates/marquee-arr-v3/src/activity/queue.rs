//! Arr v3 `/queue`, `/queue/status`, `/queue/details`, and `/queue/bulk` handlers.
//!
//! Owns projecting live `AcquisitionService::list_queue` entries into Radarr/Sonarr queue DTOs
//! and mapping single/bulk queue removals (`removeFromClient`, `blocklist`). Does *not* own
//! CDH polling or download state transitions (`marquee-core::acquisition::cdh`).
//! Invariant: respects `scoped_library_id` filtering and O(N+M) bulk lookup without SeaORM access.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use chrono::{Duration, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use marquee_core::{AppRuntime, QueueEntryView};
use marquee_domain::{DownloadState, LibraryId, MediaType};

use crate::media::{
    arr_quality_payload, format_single_episode_arr, load_target_detail_and_item_map,
    movie_to_arr_json, series_to_arr_json,
};
use crate::{
    ArrAuditContext, ArrError, ArrId, ArrPrincipal, ArrQuery, ArrRequireQueueManage, ArrScope,
    ArrScopeExt,
};

use super::{EmbedOptions, arr_page_response, load_target_scope_map_for_ids};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArrQueueBulkDeleteBody {
    #[serde(default)]
    pub ids: Vec<i64>,
}

fn synthetic_queue_id(client_id: &str, external_id: &str) -> i64 {
    // Deterministic non-zero FNV-1a hash in [1_000_000_000, 1_999_999_999] so it never
    // collides with small DB tracked_download IDs or emits 0.
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in client_id
        .as_bytes()
        .iter()
        .chain([&b':'])
        .chain(external_id.as_bytes())
    {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    1_000_000_000 + (hash % 1_000_000_000) as i64
}

fn format_timeleft(eta_seconds: Option<i64>) -> Option<String> {
    let secs = eta_seconds.filter(|&s| s >= 0)?;
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let hours = rem / 3600;
    let mins = (rem % 3600) / 60;
    let s = rem % 60;
    if days > 0 {
        Some(format!("{days}.{hours:02}:{mins:02}:{s:02}"))
    } else {
        Some(format!("{hours:02}:{mins:02}:{s:02}"))
    }
}

fn tracked_download_status_and_state(entry: &QueueEntryView) -> (&'static str, &'static str) {
    if let Some(td) = entry.tracked_download.as_ref() {
        let status = match td.state {
            DownloadState::NeedsManualImport => "warning",
            DownloadState::Failed => "error",
            _ => "ok",
        };
        let state = match td.state {
            DownloadState::Submitting | DownloadState::Queued | DownloadState::Downloading => {
                "downloading"
            }
            DownloadState::Relocating => "importPending",
            DownloadState::Importing => "importing",
            DownloadState::NeedsManualImport => "importBlocked",
            DownloadState::ImportedSeeding | DownloadState::Imported => "imported",
            DownloadState::Failed => "failed",
            DownloadState::Removed => "ignored",
        };
        (status, state)
    } else {
        let status = if entry.item.status.eq_ignore_ascii_case("failed") {
            "error"
        } else if entry.item.is_stalled || entry.item.is_metadata_stalled {
            "warning"
        } else {
            "ok"
        };
        let state = if entry.item.status.eq_ignore_ascii_case("failed") {
            "failed"
        } else if entry.item.status.eq_ignore_ascii_case("completed")
            || entry.item.status.eq_ignore_ascii_case("seeding")
        {
            "importPending"
        } else {
            "downloading"
        };
        (status, state)
    }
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

fn queue_entry_to_arr(
    entry: &QueueEntryView,
    media_type: Option<MediaType>,
    embed: EmbedOptions,
    detail_map: &HashMap<i64, (marquee_core::VersionTargetDetail, marquee_core::MediaItemDetail)>,
    rf_map: &HashMap<i64, String>,
    cover_ctx: crate::media::MediaCoverCtx,
) -> Value {
    let td = entry.tracked_download.as_ref();
    let total = entry.item.size_bytes;
    let remaining = entry.item.remaining_bytes;
    let target_id = td.and_then(|t| t.version_target_id).map(|v| v.as_i64());
    let (movie_id, series_id) = match media_type {
        Some(MediaType::Movie) => (target_id, None),
        Some(MediaType::Series | MediaType::Anime) => (None, target_id),
        None => (None, None),
    };
    let episode_id = td.and_then(|t| t.episode_ids.first()).map(|e| e.as_i64());
    let (tracked_status, tracked_state) = tracked_download_status_and_state(entry);
    let id = td
        .map(|t| t.id.as_i64())
        .filter(|&v| v > 0)
        .unwrap_or_else(|| synthetic_queue_id(&entry.item.client_id, &entry.item.external_id));
    let timeleft = format_timeleft(entry.item.eta_seconds);
    let est_completion = entry
        .item
        .eta_seconds
        .filter(|&s| (0..8_640_000).contains(&s))
        .and_then(|s| Duration::try_seconds(s).and_then(|d| Utc::now().checked_add_signed(d)));

    let mut obj = json!({
        "id": id,
        "title": entry.item.title,
        "size": total,
        "sizeleft": remaining,
        "timeleft": timeleft,
        "status": entry.item.status,
        "trackedDownloadStatus": tracked_status,
        "trackedDownloadState": tracked_state,
        "statusMessages": td.and_then(|t| t.status_message.clone()).map(|m| vec![json!({ "title": m, "messages": [m] })]).unwrap_or_default(),
        "errorMessage": entry.item.error_message.clone().unwrap_or_default(),
        "downloadId": entry.item.external_id,
        "protocol": entry.item.protocol.as_str(),
        "downloadClient": entry.item.client_name,
        "indexer": td.and_then(|t| t.indexer_name.clone()).unwrap_or_default(),
        "outputPath": entry.item.mapped_output_path.clone().or_else(|| entry.item.remote_output_path.clone()).unwrap_or_default(),
        "quality": arr_quality_payload(td.and_then(|t| t.quality.as_deref())),
        "customFormats": [],
        "customFormatScore": td.and_then(|t| t.custom_format_score).unwrap_or(0),
        "languages": [{ "id": 1, "name": "English" }],
    });
    if let Some(map) = obj.as_object_mut() {
        if let Some(mid) = movie_id {
            map.insert("movieId".to_string(), json!(mid));
        }
        if let Some(sid) = series_id {
            map.insert("seriesId".to_string(), json!(sid));
        }
        if let Some(eid) = episode_id {
            map.insert("episodeId".to_string(), json!(eid));
        }
        if let Some(est) = est_completion {
            map.insert("estimatedCompletionTime".to_string(), json!(est));
        }
        if let Some(added) = td.map(|t| t.grabbed_at) {
            map.insert("added".to_string(), json!(added));
        }
        if let Some(tid) = target_id
            && let Some((detail, item)) = detail_map.get(&tid)
        {
            if movie_id.is_some() && embed.include_movie {
                map.insert("movie".to_string(), movie_to_arr_json(detail, item, rf_map, cover_ctx));
            }
            if series_id.is_some() && embed.include_series {
                map.insert("series".to_string(), series_to_arr_json(detail, item, rf_map, cover_ctx));
            }
            if series_id.is_some()
                && embed.include_episode
                && let Some(eid) = episode_id
                && let Some(ep) = format_single_episode_arr(
                    detail,
                    item,
                    eid,
                    embed.include_episode_file,
                    Some(rf_map),
                )
            {
                map.insert("episode".to_string(), ep);
            }
        }
    }
    obj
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
    let mut scoped = filter_queue_for_scope(&all, &target_map, scope, include_unknown);

    scoped.retain(|(entry, mt)| {
        let tid = entry
            .tracked_download
            .as_ref()
            .and_then(|t| t.version_target_id)
            .map(|v| v.as_i64());
        if let Some(ref allow) = movie_ids
            && !(*mt == Some(MediaType::Movie) && tid.is_some_and(|id| allow.contains(&id)))
        {
            return false;
        }
        if let Some(ref allow) = series_ids
            && !(matches!(mt, Some(MediaType::Series | MediaType::Anime))
                && tid.is_some_and(|id| allow.contains(&id)))
        {
            return false;
        }
        if let Some(ref allow) = episode_ids {
            let matches_ep = entry
                .tracked_download
                .as_ref()
                .is_some_and(|t| t.episode_ids.iter().any(|e| allow.contains(&e.as_i64())));
            if !matches_ep {
                return false;
            }
        }
        protocol_filter.is_empty()
            || protocol_filter.contains(&entry.item.protocol.as_str().to_ascii_lowercase())
    });

    let embed = EmbedOptions::from_query(&q);
    let total = scoped.len() as u64;
    let page = q.page().unwrap_or(1).max(1);
    let page_size = q.page_size().unwrap_or(20).clamp(1, 200);
    let offset = usize::try_from((page - 1).saturating_mul(page_size)).unwrap_or(usize::MAX);
    let page_slice: Vec<(&QueueEntryView, Option<MediaType>)> = scoped
        .into_iter()
        .skip(offset)
        .take(page_size as usize)
        .collect();
    let (detail_map, rf_map) = if embed.any() {
        let tids = page_slice
            .iter()
            .filter_map(|(e, _)| e.tracked_download.as_ref().and_then(|t| t.version_target_id));
        load_target_detail_and_item_map(&runtime, tids).await?
    } else {
        (HashMap::new(), HashMap::new())
    };
    let cover_ctx = crate::media::MediaCoverCtx {
        scope,
        cache_enabled: crate::media::mediacover_cache_enabled(&runtime).await,
    };
    let records: Vec<Value> = page_slice
        .into_iter()
        .map(|(entry, mt)| queue_entry_to_arr(entry, mt, embed, &detail_map, &rf_map, cover_ctx))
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
        .remove_queue_item_with_client_control(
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
    if body.ids.len() > 200 {
        return Err(ArrError::bad_request("ids cannot exceed 200 entries"));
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
    let mut seen_ids = HashSet::with_capacity(body.ids.len());
    let mut removed = 0usize;
    for id in body.ids {
        if !seen_ids.insert(id) {
            continue;
        }
        if let Some(entry) = scoped_by_id.get(&id)
            && let Some(td) = entry.tracked_download.as_ref()
        {
            runtime
                .acquisition
                .remove_queue_item_with_client_control(
                    td.client_id,
                    &entry.item.external_id,
                    remove_from_client,
                    remove_from_client,
                    blocklist,
                )
                .await?;
            removed += 1;
        }
    }
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "queue.bulk_removed",
            None,
            audit_ctx,
            Some(json!({
                "removed": removed,
                "remove_from_client": remove_from_client,
                "blocklist": blocklist,
                "via": "arr_v3",
                "scope": scope.scope_tag(),
            })),
        )
        .await;
    Ok(StatusCode::OK)
}

pub async fn queue_details(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("queue.view")?;
    let movie_id = q.get_i64("movieId");
    let series_id = q.get_i64("seriesId");
    let episode_ids = q.get_i64_set("episodeIds");

    let all = runtime.acquisition.list_queue().await?;
    let target_map = load_target_scope_map_for_queue(&runtime, &all).await?;
    let mut scoped = filter_queue_for_scope(&all, &target_map, scope, false);
    scoped.retain(|(entry, mt)| {
        let tid = entry
            .tracked_download
            .as_ref()
            .and_then(|t| t.version_target_id)
            .map(|v| v.as_i64());
        if let Some(mid) = movie_id
            && !(*mt == Some(MediaType::Movie) && tid == Some(mid))
        {
            return false;
        }
        if let Some(sid) = series_id
            && !(matches!(mt, Some(MediaType::Series | MediaType::Anime)) && tid == Some(sid))
        {
            return false;
        }
        if let Some(ref allow) = episode_ids {
            let matches_ep = entry
                .tracked_download
                .as_ref()
                .is_some_and(|t| t.episode_ids.iter().any(|e| allow.contains(&e.as_i64())));
            if !matches_ep {
                return false;
            }
        }
        true
    });
    let embed = EmbedOptions::from_query(&q);
    let (detail_map, rf_map) = if embed.any() {
        let tids = scoped
            .iter()
            .filter_map(|(e, _)| e.tracked_download.as_ref().and_then(|t| t.version_target_id));
        load_target_detail_and_item_map(&runtime, tids).await?
    } else {
        (HashMap::new(), HashMap::new())
    };
    let cover_ctx = crate::media::MediaCoverCtx {
        scope,
        cache_enabled: crate::media::mediacover_cache_enabled(&runtime).await,
    };
    Ok(Json(Value::Array(
        scoped
            .into_iter()
            .map(|(entry, mt)| queue_entry_to_arr(entry, mt, embed, &detail_map, &rf_map, cover_ctx))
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
    let total = scoped.len();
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
    use super::*;

    #[test]
    fn format_timeleft_and_synthetic_queue_id_are_valid() {
        assert_eq!(format_timeleft(None), None);
        assert_eq!(format_timeleft(Some(-10)), None);
        assert_eq!(format_timeleft(Some(3661)).as_deref(), Some("01:01:01"));
        assert_eq!(format_timeleft(Some(90061)).as_deref(), Some("1.01:01:01"));

        let id1 = synthetic_queue_id("1", "abc123");
        let id2 = synthetic_queue_id("1", "abc123");
        let id3 = synthetic_queue_id("1", "def456");
        assert!(id1 > 0);
        assert_eq!(id1, id2);
        assert_ne!(id1, id3);
    }
}
