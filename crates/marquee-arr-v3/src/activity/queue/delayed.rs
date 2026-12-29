//! Delayed-grab projection, formatting, and grab/cancel helpers for Arr v3 `/queue`.
//!
//! Owns mapping `PendingDelayedGrabView` rows into Arr v3 `delay` queue records with
//! non-colliding IDs (`DELAYED_QUEUE_ID_OFFSET`), plus `grab_queue_item` and `grab_queue_bulk`.
//! Does *not* own delayed-grab scheduling or execution (`marquee-core::acquisition`).
//! Invariant: delayed IDs live in `[1_000_000_001, 1_499_999_999]` (below synthetic IDs and
//! signed 32-bit `i32::MAX`) and enforce `ArrScope` + `queue.manage` RBAC.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};

use marquee_core::{AppRuntime, PageRequest, PendingDelayedGrabView};
use marquee_domain::{DelayedGrabState, LibraryId, MediaType, PendingDelayedGrabId};

use crate::media::{
    MediaCoverCtx, arr_languages_from_release_title, arr_quality_payload,
    format_single_episode_arr, movie_to_arr_json, series_to_arr_json,
};
use crate::quality::arr_custom_formats_for_title;
use crate::{ArrAuditContext, ArrError, ArrId, ArrRequireQueueManage, ArrScope, ArrScopeExt};

use super::super::{EmbedOptions, load_target_scope_map_for_ids};
use super::mapping::format_timeleft;

/// Offset applied to pending delayed-grab IDs inside Arr v3 `/queue` responses.
pub(super) const DELAYED_QUEUE_ID_OFFSET: i64 = 1_000_000_000;
/// Upper exclusive bound separating delayed queue IDs from synthetic unmanaged client IDs.
pub(super) const SYNTHETIC_QUEUE_ID_BASE: i64 = 1_500_000_000;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArrQueueGrabBulkBody {
    #[serde(default)]
    pub ids: Vec<i64>,
}

pub(super) fn delayed_grab_id_from_queue_id(queue_id: i64) -> Option<PendingDelayedGrabId> {
    if queue_id > DELAYED_QUEUE_ID_OFFSET && queue_id < SYNTHETIC_QUEUE_ID_BASE {
        Some(PendingDelayedGrabId::new(queue_id - DELAYED_QUEUE_ID_OFFSET))
    } else {
        None
    }
}

pub(super) async fn load_scoped_pending_delayed_grab(
    runtime: &AppRuntime,
    scope: ArrScope,
    delayed_id: PendingDelayedGrabId,
) -> Result<Option<(PendingDelayedGrabView, MediaType)>, ArrError> {
    let Some(d) = runtime
        .acquisition
        .get_pending_delayed_grab(delayed_id)
        .await?
    else {
        return Ok(None);
    };
    if d.state != DelayedGrabState::Pending {
        return Ok(None);
    }
    let scope_map =
        load_target_scope_map_for_ids(runtime, std::iter::once(d.version_target_id)).await?;
    let Some(&(lib_id, mt)) = scope_map.get(&d.version_target_id.as_i64()) else {
        return Ok(None);
    };
    if !scope.allows_library(lib_id, mt) {
        return Ok(None);
    }
    Ok(Some((d, mt)))
}

pub(super) async fn load_scoped_delayed_grabs(
    runtime: &AppRuntime,
    scope: ArrScope,
) -> Result<Vec<(PendingDelayedGrabView, MediaType)>, ArrError> {
    const MAX_DELAYED_PAGES: u64 = 50;
    const PAGE_SIZE: u64 = 200;
    let mut all_items = Vec::new();
    for page_num in 1..=MAX_DELAYED_PAGES {
        let page = runtime
            .acquisition
            .list_pending_delayed_grabs(
                Some(DelayedGrabState::Pending),
                None,
                PageRequest {
                    page: Some(page_num),
                    page_size: Some(PAGE_SIZE),
                },
            )
            .await?;
        let has_more = page.has_more;
        all_items.extend(page.items);
        if !has_more {
            break;
        }
    }
    if all_items.is_empty() {
        return Ok(Vec::new());
    }
    let scope_map: HashMap<i64, (LibraryId, MediaType)> =
        load_target_scope_map_for_ids(runtime, all_items.iter().map(|d| d.version_target_id))
            .await?;
    let mut out = Vec::new();
    for d in all_items {
        if let Some(&(lib_id, mt)) = scope_map.get(&d.version_target_id.as_i64())
            && scope.allows_library(lib_id, mt)
        {
            out.push((d, mt));
        }
    }
    Ok(out)
}

pub(super) fn delayed_grab_to_arr(
    d: &PendingDelayedGrabView,
    media_type: MediaType,
    embed: EmbedOptions,
    detail_map: &HashMap<i64, (marquee_core::VersionTargetDetail, marquee_core::MediaItemDetail)>,
    rf_map: &HashMap<i64, String>,
    cover_ctx: &MediaCoverCtx,
) -> Value {
    let tid = d.version_target_id.as_i64();
    let is_movie = media_type == MediaType::Movie;
    let episode_id = d.episode_ids.first().map(|e| e.as_i64());
    let secs_left = (d.grab_after_at - Utc::now()).num_seconds().max(0);
    let total = d.size_bytes.unwrap_or(0);
    let mut season_number: Option<i32> = None;
    let mut ep_has_file: Option<bool> = None;
    if let Some((detail, _)) = detail_map.get(&tid)
        && let Some(eid) = episode_id
        && let Some(tep) = detail
            .episodes
            .iter()
            .find(|e| e.episode_id.as_i64() == eid)
    {
        season_number = Some(tep.season_number);
        ep_has_file = Some(tep.has_file);
    }

    let mut obj = json!({
        "id": DELAYED_QUEUE_ID_OFFSET.saturating_add(d.id.as_i64()),
        "title": d.release_title,
        "size": total,
        "sizeleft": total,
        "timeleft": format_timeleft(Some(secs_left)),
        "estimatedCompletionTime": d.grab_after_at,
        "added": d.created_at,
        "status": "delay",
        "trackedDownloadStatus": "ok",
        "trackedDownloadState": "downloading",
        "statusMessages": [{ "title": d.reason, "messages": [d.reason] }],
        "errorMessage": "",
        "downloadId": format!("delay-{}", d.id.as_i64()),
        "protocol": d.protocol.as_str(),
        "downloadClient": "",
        "downloadClientHasPostImportCategory": false,
        "indexer": d.indexer_name.clone().unwrap_or_default(),
        "outputPath": "",
        "quality": arr_quality_payload(d.quality.as_deref()),
        "customFormats": arr_custom_formats_for_title(&d.release_title, cover_ctx.ruleset.as_deref()),
        "customFormatScore": d.custom_format_score.unwrap_or(0),
        "languages": arr_languages_from_release_title(&d.release_title),
    });
    if let Some(map) = obj.as_object_mut() {
        if is_movie {
            map.insert("movieId".to_string(), json!(tid));
        } else {
            map.insert("seriesId".to_string(), json!(tid));
            if let Some(eid) = episode_id {
                map.insert("episodeId".to_string(), json!(eid));
            }
            if let Some(sn) = season_number {
                map.insert("seasonNumber".to_string(), json!(sn));
            }
            if let Some(hf) = ep_has_file {
                map.insert("episodeHasFile".to_string(), json!(hf));
            }
        }
        if let Some((detail, item)) = detail_map.get(&tid) {
            if is_movie && embed.include_movie {
                map.insert(
                    "movie".to_string(),
                    movie_to_arr_json(detail, item, rf_map, cover_ctx),
                );
            }
            if !is_movie && embed.include_series {
                map.insert(
                    "series".to_string(),
                    series_to_arr_json(detail, item, rf_map, cover_ctx),
                );
            }
            if !is_movie
                && embed.include_episode
                && let Some(eid) = episode_id
                && let Some(ep) = format_single_episode_arr(
                    detail,
                    item,
                    eid,
                    embed.include_episode_file,
                    Some(rf_map),
                    None,
                    cover_ctx.ruleset.as_deref(),
                )
            {
                map.insert("episode".to_string(), ep);
            }
        }
    }
    obj
}

/// `POST /queue/grab/{id}` — immediately dispatches a pending delayed grab in scope.
pub async fn grab_queue_item(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireQueueManage(principal): ArrRequireQueueManage,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    let Some(delayed_id) = delayed_grab_id_from_queue_id(id) else {
        return Err(ArrError::not_found(format!("Queue item {id} not found")));
    };
    if load_scoped_pending_delayed_grab(&runtime, scope, delayed_id)
        .await?
        .is_none()
    {
        return Err(ArrError::not_found(format!("Queue item {id} not found")));
    }
    runtime.acquisition.grab_delayed_now(delayed_id).await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "queue.delayed_grab_forced",
            None,
            audit_ctx,
            Some(json!({
                "pending_grab_id": delayed_id.as_i64(),
                "via": "arr_v3",
                "scope": scope.scope_tag(),
            })),
        )
        .await;
    Ok(StatusCode::OK)
}

/// `POST /queue/grab/bulk` — immediately dispatches multiple pending delayed grabs in scope.
pub async fn grab_queue_bulk(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireQueueManage(principal): ArrRequireQueueManage,
    Json(body): Json<ArrQueueGrabBulkBody>,
) -> Result<StatusCode, ArrError> {
    if body.ids.is_empty() {
        return Err(ArrError::bad_request("ids must not be empty"));
    }
    if body.ids.len() > 200 {
        return Err(ArrError::bad_request("ids cannot exceed 200 entries"));
    }
    if body.ids.iter().any(|&id| id <= 0) {
        return Err(ArrError::bad_request("ids entries must be positive integers"));
    }
    let scoped = load_scoped_delayed_grabs(&runtime, scope).await?;
    let scoped_ids: HashSet<i64> = scoped.into_iter().map(|(d, _)| d.id.as_i64()).collect();
    let mut seen = HashSet::with_capacity(body.ids.len());
    let mut to_grab = Vec::with_capacity(body.ids.len());
    for qid in body.ids {
        let Some(delayed_id) = delayed_grab_id_from_queue_id(qid) else {
            return Err(ArrError::not_found(format!("Queue item {qid} not found")));
        };
        if !scoped_ids.contains(&delayed_id.as_i64()) {
            return Err(ArrError::not_found(format!("Queue item {qid} not found")));
        }
        if seen.insert(delayed_id.as_i64()) {
            to_grab.push(delayed_id);
        }
    }
    let mut grabbed = 0usize;
    let mut first_err: Option<ArrError> = None;
    for delayed_id in to_grab {
        match runtime.acquisition.grab_delayed_now(delayed_id).await {
            Ok(_) => grabbed += 1,
            Err(err) => {
                first_err = Some(err.into());
                break;
            }
        }
    }
    if grabbed > 0 {
        let _ = runtime
            .auth
            .record_audit(
                Some(principal.user_id),
                "queue.delayed_grab_bulk_forced",
                None,
                audit_ctx,
                Some(json!({
                    "grabbed": grabbed,
                    "partial": first_err.is_some(),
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
