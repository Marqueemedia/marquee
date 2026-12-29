//! Arr v3 `/series/editor` bulk edit and bulk delete handlers.
//!
//! Owns validating `seriesIds` scope and root-folder relocation preconditions before applying any
//! mutations. Does *not* own single-series CRUD (`crud.rs`) or creation (`add.rs`).
//! Invariant: pre-body `ArrRequireLibraryManage`/`ArrRequireLibraryDelete`, `applyTags` defaults
//! to `"add"`, and `moveFiles: true` is rejected when `read_only_mode` is enabled.

use std::sync::Arc;

use axum::{Json, extract::State, http::StatusCode};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use marquee_core::{AppRuntime, MoveCollisionAction, MoveTargetRequest, UpdateVersionTargetInput};
use marquee_domain::{MediaType, VersionTargetId};

use super::MAX_EDITOR_IDS;
use super::super::{
    load_mediacover_ctx, load_scoped_target_and_item, parse_arr_apply_tags,
    resolve_exact_scoped_root_folder, root_folder_path_map, series_to_arr_json,
    validate_arr_quality_profile, validate_arr_tags_exist,
};
use crate::{
    ArrAuditContext, ArrError, ArrRequireLibraryDelete, ArrRequireLibraryManage, ArrScopeExt,
    parse_strict_positive_i64_array,
};

pub async fn bulk_edit_series(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireLibraryManage(principal): ArrRequireLibraryManage,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    let obj = body
        .as_object()
        .ok_or_else(|| ArrError::bad_request("Request body must be a JSON object"))?;
    let raw_ids = obj
        .get("seriesIds")
        .ok_or_else(|| ArrError::bad_request("seriesIds must be a non-empty array"))?;
    let series_ids = parse_strict_positive_i64_array(raw_ids, "seriesIds", MAX_EDITOR_IDS)?;
    if series_ids.is_empty() {
        return Err(ArrError::bad_request("seriesIds must be a non-empty array"));
    }

    let move_files = body
        .get("moveFiles")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let read_only = runtime
        .importer
        .get_media_management_config()
        .await?
        .read_only_mode;

    let monitored = body.get("monitored").and_then(Value::as_bool);
    let quality_profile_id =
        validate_arr_quality_profile(&runtime, body.get("qualityProfileId"), false)
            .await?
            .map(Some);
    let use_season_folders = body.get("seasonFolder").and_then(Value::as_bool);
    let req_tags = validate_arr_tags_exist(&runtime, body.get("tags")).await?;
    let apply_tags = parse_arr_apply_tags(&body)?;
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

    // Validate all requested targets belong to scope (and match destination library / read-only
    // preconditions when relocating) before mutating any target.
    let mut loaded = Vec::with_capacity(series_ids.len());
    for id in &series_ids {
        let pair =
            load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(*id), false, "Series")
                .await?;
        if let Some((dest_lib_id, dest_rf_id)) = root_folder_target {
            if pair.0.summary.library_id != dest_lib_id {
                return Err(ArrError::bad_request(format!(
                    "Series {} belongs to a different library than the requested rootFolderPath",
                    pair.0.summary.id.as_i64()
                )));
            }
            if move_files
                && pair.0.summary.root_folder_id != dest_rf_id
                && !pair.0.files.is_empty()
                && read_only
            {
                return Err(ArrError::conflict(
                    "Cannot move files while Read-Only Safe Mode is enabled",
                ));
            }
        }
        loaded.push(pair);
    }
    if move_files && read_only && root_folder_target.is_none() {
        return Err(ArrError::conflict(
            "Cannot move files while Read-Only Safe Mode is enabled",
        ));
    }

    let cancel = CancellationToken::new();
    for (detail, _) in &loaded {
        if let Some((dest_lib_id, dest_rf_id)) = root_folder_target
            && detail.summary.root_folder_id != dest_rf_id
        {
            let check_req = MoveTargetRequest {
                version_target_id: detail.summary.id,
                dest_library_id: dest_lib_id,
                dest_root_folder_id: dest_rf_id,
                dest_folder_path: None,
                new_label: None,
                new_edition: None,
                new_tag_ids: None,
                move_files,
                collision_action: MoveCollisionAction::Fail,
                routing_mode: None,
                routed_by_rule_id: None,
            };
            runtime
                .targets
                .preflight_move_check(&check_req, &cancel)
                .await?;
        }
    }

    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    let cover_ctx = load_mediacover_ctx(&runtime, scope).await;
    let mut out = Vec::with_capacity(loaded.len());
    let mut applied_ids = Vec::with_capacity(loaded.len());

    let loop_res: Result<(), ArrError> = async {
        for (detail, item) in loaded {
            let needs_move = root_folder_target
                .is_some_and(|(_, dest_rf_id)| detail.summary.root_folder_id != dest_rf_id);
            if needs_move && let Some((dest_lib_id, dest_rf_id)) = root_folder_target {
                runtime
                    .targets
                    .move_target(
                        MoveTargetRequest {
                            version_target_id: detail.summary.id,
                            dest_library_id: dest_lib_id,
                            dest_root_folder_id: dest_rf_id,
                            dest_folder_path: None,
                            new_label: None,
                            new_edition: None,
                            new_tag_ids: None,
                            move_files,
                            collision_action: MoveCollisionAction::Fail,
                            routing_mode: None,
                            routed_by_rule_id: None,
                        },
                        cancel.clone(),
                    )
                    .await?;
            }
            let next_tags = req_tags.as_ref().map(|tags| match apply_tags {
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
                "replace" => tags.clone(),
                _ => unreachable!("parse_arr_apply_tags validates enum"),
            });
            let has_meta_update = quality_profile_id.is_some()
                || monitored.is_some()
                || use_season_folders.is_some()
                || next_tags.is_some();
            let updated = if has_meta_update {
                runtime
                    .targets
                    .update_target(
                        detail.summary.id,
                        UpdateVersionTargetInput {
                            quality_profile_id,
                            monitored,
                            use_season_folders,
                            tag_ids: next_tags,
                            suppress_auto_move: scope.library_id().is_some(),
                            ..Default::default()
                        },
                    )
                    .await?
            } else {
                runtime.targets.get_target(detail.summary.id).await?
            };
            applied_ids.push(detail.summary.id.as_i64());
            out.push(series_to_arr_json(&updated, &item, &rf_map, &cover_ctx));
        }
        Ok(())
    }
    .await;

    let partial_failure = loop_res.is_err();
    if !applied_ids.is_empty() {
        let _ = runtime
            .auth
            .record_audit(
                Some(principal.user_id),
                "media.targets_bulk_edited",
                None,
                audit_ctx,
                Some(json!({
                    "target_ids": applied_ids,
                    "media_type": "series",
                    "move_files": move_files,
                    "partial_failure": partial_failure,
                    "via": "arr_v3",
                })),
            )
            .await;
    }
    loop_res?;

    Ok(Json(Value::Array(out)))
}

pub async fn bulk_delete_series(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireLibraryDelete(principal): ArrRequireLibraryDelete,
    Json(body): Json<Value>,
) -> Result<StatusCode, ArrError> {
    let obj = body
        .as_object()
        .ok_or_else(|| ArrError::bad_request("Request body must be a JSON object"))?;
    let raw_ids = obj
        .get("seriesIds")
        .ok_or_else(|| ArrError::bad_request("seriesIds must be a non-empty array"))?;
    let series_ids = parse_strict_positive_i64_array(raw_ids, "seriesIds", MAX_EDITOR_IDS)?;
    if series_ids.is_empty() {
        return Err(ArrError::bad_request("seriesIds must be a non-empty array"));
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
    for id in &series_ids {
        let (detail, _) =
            load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(*id), false, "Series")
                .await?;
        validated.push(detail.summary.id);
    }

    for tid in validated {
        runtime
            .targets
            .delete_target(tid, delete_files, add_excl)
            .await?;
    }
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "media.targets_bulk_deleted",
            None,
            audit_ctx,
            Some(json!({
                "target_ids": series_ids,
                "media_type": "series",
                "delete_files": delete_files,
                "add_exclusion": add_excl,
                "via": "arr_v3",
            })),
        )
        .await;
    Ok(StatusCode::OK)
}
