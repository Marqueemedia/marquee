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
    AppRuntime, AuthPrincipal, BlocklistFilter, JOB_LIBRARY_RESCAN, JOB_ORGANIZE_APPLY,
    JOB_ORGANIZE_APPLY_BULK,
};
use marquee_domain::{LibraryId, MediaItemId, QueueClass, VersionTargetId};

use crate::media::load_scoped_target_and_item;
use crate::{ArrError, ArrScope, parse_strict_positive_i64_array};

use super::super::MAX_COMMAND_TARGET_IDS;
use super::{
    collect_strict_body_i64_ids, enqueue_arr_command_job, ensure_target_in_scoped_library,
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
    let (movie_ids, movie_explicit) =
        collect_strict_body_i64_ids(body_obj, "movieId", "movieIds", MAX_COMMAND_TARGET_IDS)?;
    let (series_ids, series_explicit) =
        collect_strict_body_i64_ids(body_obj, "seriesId", "seriesIds", MAX_COMMAND_TARGET_IDS)?;
    let file_ids = match body_obj.get("files") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let parsed = parse_strict_positive_i64_array(v, "files", MAX_COMMAND_TARGET_IDS)?;
            if parsed.is_empty() {
                return Err(ArrError::bad_request(
                    "RenameFiles 'files' must not be empty when provided",
                ));
            }
            Some(parsed)
        }
    };
    let is_movie = name == "RenameMovie"
        || (name == "RenameFiles"
            && (!movie_ids.is_empty()
                || (series_ids.is_empty()
                    && (movie_explicit || (!series_explicit && scope == ArrScope::Radarr)))));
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
    if file_ids.is_some() && target_ids.len() != 1 {
        return Err(ArrError::bad_request(
            "RenameFiles with explicit 'files' requires exactly one target ID",
        ));
    }
    let mut validated_ids = Vec::with_capacity(target_ids.len());
    let mut single_detail_files = None;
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
        if file_ids.is_some() {
            single_detail_files = Some(detail.files);
        }
        validated_ids.push(tid);
    }

    if let (Some(req_files), Some(target_files)) = (file_ids.as_ref(), single_detail_files.as_ref())
    {
        let owned: HashSet<i64> = target_files.iter().map(|f| f.id.as_i64()).collect();
        for &fid in req_files {
            if !owned.contains(&fid) {
                return Err(ArrError::not_found(format!(
                    "Media file {fid} not found on {label} {}",
                    validated_ids[0]
                )));
            }
        }
    }

    let (kind, dedup_key, mut payload) = if validated_ids.len() == 1 {
        let first_tid = validated_ids[0];
        let mut p = json!({
            "target_id": first_tid,
            "arr_command": name,
            "arr_scope": scope.scope_tag(),
        });
        let dedup = if let Some(req_files) = file_ids {
            if let Some(obj) = p.as_object_mut() {
                obj.insert("file_ids".to_string(), json!(req_files));
            }
            None
        } else {
            Some(marquee_core::jobs::organize_apply_dedup_key(
                VersionTargetId::new(first_tid),
            ))
        };
        (JOB_ORGANIZE_APPLY, dedup, p)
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
    enqueue_arr_command_job(
        runtime,
        scope,
        principal,
        kind,
        QueueClass::DiskIo,
        dedup_key,
        payload,
    )
    .await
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
    let (is_movie, do_refresh, label, (target_ids, was_explicit)) = match name {
        "RefreshMovie" => (
            true,
            true,
            "Movie",
            collect_strict_body_i64_ids(body_obj, "movieId", "movieIds", MAX_COMMAND_TARGET_IDS)?,
        ),
        "RescanMovie" => (
            true,
            false,
            "Movie",
            collect_strict_body_i64_ids(body_obj, "movieId", "movieIds", MAX_COMMAND_TARGET_IDS)?,
        ),
        "RefreshSeries" => (
            false,
            true,
            "Series",
            collect_strict_body_i64_ids(body_obj, "seriesId", "seriesIds", MAX_COMMAND_TARGET_IDS)?,
        ),
        "RescanSeries" => (
            false,
            false,
            "Series",
            collect_strict_body_i64_ids(body_obj, "seriesId", "seriesIds", MAX_COMMAND_TARGET_IDS)?,
        ),
        _ => return Ok(None),
    };
    if target_ids.is_empty() {
        if was_explicit {
            return Err(ArrError::bad_request(
                "Explicit target ID array must not be empty",
            ));
        }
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
    let mut first_resp = None;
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
        let resp = enqueue_arr_command_job(
            runtime,
            scope,
            principal,
            JOB_LIBRARY_RESCAN,
            QueueClass::DiskIo,
            Some(format!("scan:target:{tid}")),
            Value::Object(p),
        )
        .await?;
        if first_resp.is_none() {
            first_resp = Some(resp);
        }
    }
    Ok(first_resp)
}
