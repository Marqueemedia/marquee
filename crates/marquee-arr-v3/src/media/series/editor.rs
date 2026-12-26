//! Arr v3 `/series/editor` bulk edit and bulk delete handlers.
//!
//! Owns validating `seriesIds` scope and root-folder relocation preconditions before applying any
//! mutations. Does *not* own single-series CRUD (`crud.rs`) or creation (`add.rs`).
//! Invariant: pre-body `ArrRequireLibraryManage`/`ArrRequireLibraryDelete`, `applyTags` defaults
//! to `"add"`, and `moveFiles: true` is rejected when `read_only_mode` is enabled.

use std::collections::HashSet;
use std::sync::Arc;

use axum::{Json, extract::State, http::StatusCode};
use serde_json::Value;

use marquee_core::{AppRuntime, UpdateVersionTargetInput};
use marquee_domain::{MediaType, QualityProfileId, TagId, VersionTargetId};

use super::MAX_EDITOR_IDS;
use super::super::{
    MediaCoverCtx, load_scoped_target_and_item, mediacover_cache_enabled,
    resolve_exact_scoped_root_folder, root_folder_path_map, series_to_arr_json,
};
use crate::{ArrError, ArrRequireLibraryDelete, ArrRequireLibraryManage, ArrScopeExt};

pub async fn bulk_edit_series(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireLibraryManage(_principal): ArrRequireLibraryManage,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    let series_ids: Vec<i64> = body
        .get("seriesIds")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_i64)
                .filter(|v| *v > 0)
                .collect()
        })
        .unwrap_or_default();
    if series_ids.is_empty() {
        return Err(ArrError::bad_request("seriesIds must be a non-empty array"));
    }
    if series_ids.len() > MAX_EDITOR_IDS {
        return Err(ArrError::bad_request(format!(
            "seriesIds cannot exceed {MAX_EDITOR_IDS} entries"
        )));
    }

    let move_files = body
        .get("moveFiles")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if move_files && runtime.importer.get_media_management_config().await?.read_only_mode {
        return Err(ArrError::conflict(
            "Cannot move files while Read-Only Safe Mode is enabled",
        ));
    }

    let monitored = body.get("monitored").and_then(Value::as_bool);
    let quality_profile_id = body
        .get("qualityProfileId")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
        .map(|v| Some(QualityProfileId::new(v)));
    let use_season_folders = body.get("seasonFolder").and_then(Value::as_bool);
    let root_folder_target = if let Some(rf_path) = body
        .get("rootFolderPath")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let (lib_id, rf_id, _) =
            resolve_exact_scoped_root_folder(&runtime, scope, MediaType::Series, rf_path)
                .await?
                .ok_or_else(|| {
                    ArrError::bad_request(format!(
                        "Root folder '{rf_path}' does not exist in this Arr scope"
                    ))
                })?;
        Some((lib_id, rf_id))
    } else {
        None
    };

    // Validate all requested targets belong to scope (and match destination library when moving)
    // before mutating any target.
    let mut loaded = Vec::with_capacity(series_ids.len());
    let mut seen = HashSet::with_capacity(series_ids.len());
    for id in series_ids {
        if !seen.insert(id) {
            continue;
        }
        let pair =
            load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(id), false, "Series")
                .await?;
        if let Some((dest_lib_id, _)) = root_folder_target
            && pair.0.summary.library_id != dest_lib_id
        {
            return Err(ArrError::bad_request(format!(
                "Series {} belongs to a different library than the requested rootFolderPath",
                pair.0.summary.id.as_i64()
            )));
        }
        loaded.push(pair);
    }

    let req_tags: Option<Vec<TagId>> = body.get("tags").and_then(Value::as_array).map(|arr| {
        arr.iter()
            .filter_map(Value::as_i64)
            .filter(|v| *v > 0)
            .map(TagId::new)
            .collect()
    });
    let apply_tags = body
        .get("applyTags")
        .and_then(Value::as_str)
        .unwrap_or("add")
        .to_ascii_lowercase();

    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    let cover_ctx = MediaCoverCtx {
        scope,
        cache_enabled: mediacover_cache_enabled(&runtime).await,
    };
    let mut out = Vec::with_capacity(loaded.len());

    for (detail, item) in loaded {
        let next_tags = req_tags.as_ref().map(|tags| match apply_tags.as_str() {
            "add" => {
                let mut merged = detail.summary.tag_ids.clone();
                for t in tags {
                    if !merged.contains(t) {
                        merged.push(*t);
                    }
                }
                merged
            }
            "remove" => detail
                .summary
                .tag_ids
                .iter()
                .copied()
                .filter(|t| !tags.contains(t))
                .collect(),
            _ => tags.clone(),
        });
        let updated = runtime
            .targets
            .update_target(
                detail.summary.id,
                UpdateVersionTargetInput {
                    root_folder_id: root_folder_target.map(|(_, rf_id)| rf_id),
                    quality_profile_id,
                    monitored,
                    use_season_folders,
                    tag_ids: next_tags,
                    ..Default::default()
                },
            )
            .await?;
        out.push(series_to_arr_json(&updated, &item, &rf_map, cover_ctx));
    }

    Ok(Json(Value::Array(out)))
}

pub async fn bulk_delete_series(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireLibraryDelete(_principal): ArrRequireLibraryDelete,
    Json(body): Json<Value>,
) -> Result<StatusCode, ArrError> {
    let series_ids: Vec<i64> = body
        .get("seriesIds")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_i64)
                .filter(|v| *v > 0)
                .collect()
        })
        .unwrap_or_default();
    if series_ids.is_empty() {
        return Err(ArrError::bad_request("seriesIds must be a non-empty array"));
    }
    if series_ids.len() > MAX_EDITOR_IDS {
        return Err(ArrError::bad_request(format!(
            "seriesIds cannot exceed {MAX_EDITOR_IDS} entries"
        )));
    }
    let delete_files = body
        .get("deleteFiles")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let add_excl = body
        .get("addImportListExclusion")
        .or_else(|| body.get("addImportExclusion"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut validated = Vec::with_capacity(series_ids.len());
    let mut seen = HashSet::with_capacity(series_ids.len());
    for id in series_ids {
        if !seen.insert(id) {
            continue;
        }
        let (detail, _) =
            load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(id), false, "Series")
                .await?;
        validated.push(detail.summary.id);
    }

    for tid in validated {
        runtime
            .targets
            .delete_target(tid, delete_files, add_excl)
            .await?;
    }
    Ok(StatusCode::OK)
}
