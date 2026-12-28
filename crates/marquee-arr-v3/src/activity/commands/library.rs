//! Arr v3 library command handlers (`ClearBlocklist`, `Rename*`, `Refresh*`, `Rescan*`).
//!
//! Owns scoped blocklist clearing, rename job enqueueing (honoring `read_only_mode`), and
//! targeted movie/series metadata refresh + disk rescan job dispatch.
//! Does *not* own search commands (`search.rs`) or downloaded-folder scans (`downloaded_scan.rs`).
//! Invariant: `RefreshMovie`/`RefreshSeries` propagate `refresh_metadata: true` (M-7) and support
//! `movieIds`/`seriesIds` batches capped at `MAX_COMMAND_TARGET_IDS`.

use std::collections::HashSet;
use std::time::Duration as StdDuration;

use axum::Json;
use axum::http::StatusCode;
use serde_json::{Map, Value, json};

use marquee_core::{
    AppRuntime, AuthPrincipal, BlocklistFilter, EnqueueJobRequest, JOB_LIBRARY_RESCAN,
    JOB_ORGANIZE_APPLY, JOB_ORGANIZE_APPLY_BULK,
};
use marquee_domain::{LibraryId, MediaItemId, QueueClass, VersionTargetId};

use crate::media::load_scoped_target_and_item;
use crate::{ArrError, ArrScope};

use super::super::MAX_COMMAND_TARGET_IDS;
use super::{
    collect_body_i64_ids, enqueue_arr_command_job, ensure_target_in_scoped_library,
    job_to_arr_command,
};

const METADATA_REFRESH_TIMEOUT_SECS: u64 = 10;

async fn try_refresh_item_metadata_bounded(runtime: &AppRuntime, media_item_id: MediaItemId) {
    let res = tokio::time::timeout(
        StdDuration::from_secs(METADATA_REFRESH_TIMEOUT_SECS),
        runtime.catalog.refresh_media_metadata(
            media_item_id,
            Some(&runtime.quality),
            &runtime.settings,
        ),
    )
    .await;
    match res {
        Ok(Ok(_)) => {}
        Ok(Err(err)) => {
            tracing::warn!(
                media_item_id = %media_item_id,
                error = %err,
                "arr_v3 command metadata refresh failed; continuing with target rescan"
            );
        }
        Err(_) => {
            tracing::warn!(
                media_item_id = %media_item_id,
                "arr_v3 command metadata refresh timed out; continuing with target rescan"
            );
        }
    }
}

pub(super) async fn handle_clear_blocklist_command(
    runtime: &AppRuntime,
    scope: ArrScope,
    scoped_library_id: Option<i64>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    let deleted = if scope == ArrScope::Unified && scoped_library_id.is_none() {
        runtime.acquisition.clear_blocklist().await?
    } else {
        let effective_scope = scoped_library_id
            .map(|id| ArrScope::Library(LibraryId::new(id)))
            .unwrap_or(scope);
        let filter = BlocklistFilter {
            media_item_id: None,
            library_id: effective_scope.library_id(),
            media_types: crate::resolve_scope_media_types(runtime, effective_scope).await?,
            protocols: None,
            ..Default::default()
        };
        runtime.acquisition.clear_blocklist_filtered(filter).await?
    };
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": 0,
            "name": "ClearBlocklist",
            "commandName": "Clear Blocklist",
            "message": format!("Cleared {deleted} blocklist entries"),
            "status": "completed",
            "result": "successful",
        })),
    ))
}

pub(super) async fn handle_rename_command(
    runtime: &AppRuntime,
    scope: ArrScope,
    principal: &AuthPrincipal,
    name: &str,
    body_obj: &Map<String, Value>,
    scoped_library_id: Option<i64>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    if runtime
        .importer
        .get_media_management_config()
        .await?
        .read_only_mode
    {
        return Err(ArrError::forbidden(
            "Read-Only Safe Mode is enabled; organize renames are blocked".to_string(),
        ));
    }
    let movie_ids = collect_body_i64_ids(body_obj, "movieId", "movieIds");
    let series_ids = collect_body_i64_ids(body_obj, "seriesId", "seriesIds");
    let is_movie = name == "RenameMovie"
        || (name == "RenameFiles"
            && (!movie_ids.is_empty()
                || (series_ids.is_empty() && scope == ArrScope::Radarr)));
    let label = if is_movie { "Movie" } else { "Series" };
    let target_ids = if is_movie { movie_ids } else { series_ids };
    if target_ids.is_empty() {
        return Err(ArrError::bad_request(
            "Rename command requires movieId/movieIds or seriesId",
        ));
    }
    if target_ids.len() > MAX_COMMAND_TARGET_IDS {
        return Err(ArrError::bad_request(format!(
            "Rename target IDs cannot exceed {MAX_COMMAND_TARGET_IDS} entries"
        )));
    }
    let mut validated_ids = Vec::with_capacity(target_ids.len());
    for tid in target_ids {
        let (detail, _) = load_scoped_target_and_item(
            runtime,
            scope,
            VersionTargetId::new(tid),
            is_movie,
            label,
        )
        .await?;
        ensure_target_in_scoped_library(detail.summary.library_id, scoped_library_id, label, tid)?;
        validated_ids.push(tid);
    }

    let (kind, dedup_key, mut payload) = if validated_ids.len() == 1 {
        let first_tid = validated_ids[0];
        (
            JOB_ORGANIZE_APPLY,
            Some(marquee_core::jobs::organize_apply_dedup_key(
                VersionTargetId::new(first_tid),
            )),
            json!({
                "target_id": first_tid,
                "arr_command": name,
                "arr_scope": scope.scope_tag(),
            }),
        )
    } else {
        (
            JOB_ORGANIZE_APPLY_BULK,
            None,
            json!({
                "target_ids": validated_ids,
                "arr_command": name,
                "arr_scope": scope.scope_tag(),
            }),
        )
    };
    if let Some(lib_id) = scoped_library_id
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("library_id".to_string(), json!(lib_id));
    }
    enqueue_arr_command_job(runtime, principal, kind, QueueClass::DiskIo, dedup_key, payload).await
}

pub(super) async fn handle_targeted_refresh_or_rescan(
    runtime: &AppRuntime,
    scope: ArrScope,
    principal: &AuthPrincipal,
    name: &str,
    body_obj: &Map<String, Value>,
    base_payload: &Map<String, Value>,
    scoped_library_id: Option<i64>,
) -> Result<Option<(StatusCode, Json<Value>)>, ArrError> {
    let (is_movie, do_refresh, label, target_ids) = match name {
        "RefreshMovie" => (
            true,
            true,
            "Movie",
            collect_body_i64_ids(body_obj, "movieId", "movieIds"),
        ),
        "RescanMovie" => (
            true,
            false,
            "Movie",
            collect_body_i64_ids(body_obj, "movieId", "movieIds"),
        ),
        "RefreshSeries" => (
            false,
            true,
            "Series",
            collect_body_i64_ids(body_obj, "seriesId", "seriesIds"),
        ),
        "RescanSeries" => (
            false,
            false,
            "Series",
            collect_body_i64_ids(body_obj, "seriesId", "seriesIds"),
        ),
        _ => return Ok(None),
    };
    if target_ids.is_empty() {
        return Ok(None);
    }
    if target_ids.len() > MAX_COMMAND_TARGET_IDS {
        return Err(ArrError::bad_request(format!(
            "Target IDs cannot exceed {MAX_COMMAND_TARGET_IDS} entries"
        )));
    }
    let mut validated = Vec::with_capacity(target_ids.len());
    for tid in target_ids {
        let pair = load_scoped_target_and_item(
            runtime,
            scope,
            VersionTargetId::new(tid),
            is_movie,
            label,
        )
        .await?;
        ensure_target_in_scoped_library(pair.0.summary.library_id, scoped_library_id, label, tid)?;
        validated.push(pair);
    }
    if do_refresh {
        let mut refreshed_items = HashSet::new();
        for (_, item) in &validated {
            if refreshed_items.insert(item.id) {
                try_refresh_item_metadata_bounded(runtime, item.id).await;
            }
        }
    }
    let mut first_job_id = None;
    for (detail, _) in validated {
        let tid = detail.summary.id.as_i64();
        let mut p = base_payload.clone();
        p.insert("version_target_id".to_string(), json!(tid));
        p.insert(
            "library_id".to_string(),
            json!(detail.summary.library_id.as_i64()),
        );
        if do_refresh {
            p.insert("refresh_metadata".to_string(), json!(true));
        }
        let enqueued = runtime
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: JOB_LIBRARY_RESCAN.to_string(),
                queue_class: QueueClass::DiskIo,
                dedup_key: Some(format!("scan:target:{tid}")),
                priority: 5,
                payload: Value::Object(p),
                max_attempts: 1,
                created_by_user_id: Some(principal.user_id),
            })
            .await?;
        if first_job_id.is_none() {
            first_job_id = Some(enqueued.job_id);
        }
    }
    let job = runtime.jobs.get(first_job_id.unwrap()).await?;
    Ok(Some((StatusCode::CREATED, Json(job_to_arr_command(&job)))))
}
