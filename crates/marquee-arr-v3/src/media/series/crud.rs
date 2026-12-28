//! Arr v3 `/series` list, get, update, and delete handlers.
//!
//! Owns batched series listing (with `?tvdbId=` fast path), single series reads, PUT updates
//! (preserving parent `monitored: false` against season overrides), and delete delegation.
//! Does *not* own series creation (`add.rs`) or bulk editor mutations (`editor.rs`).
//! Invariant: enforces pre-body `ArrRequireLibraryManage`/`ArrRequireLibraryDelete` and `ArrScope` isolation.

use std::collections::HashSet;
use std::sync::Arc;

use axum::{Json, extract::State, http::StatusCode};
use serde_json::{Value, json};

use marquee_core::{AppRuntime, TargetListFilter, UpdateMediaItemInput, UpdateVersionTargetInput};
use marquee_domain::{
    ExternalIdProvider, MediaType, MonitorNewItems, SeriesType, VersionTargetId,
};

use super::super::{
    list_scoped_targets, list_targets_with_filter, load_mediacover_ctx,
    load_scoped_target_and_item, root_folder_path_map, series_to_arr_json,
    validate_arr_quality_profile, validate_arr_tags_exist,
};
use crate::{
    ArrAuditContext, ArrError, ArrId, ArrPrincipal, ArrQuery, ArrRequireLibraryDelete,
    ArrRequireLibraryManage, ArrRequireLibraryView, ArrScope, ArrScopeExt,
};

pub async fn list_series(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    if !scope.allows_media_type(MediaType::Series) {
        return Ok(Json(Value::Array(Vec::new())));
    }
    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    let episodic_lib_ids: HashSet<i64> = libs
        .iter()
        .filter(|l| {
            matches!(l.media_type, MediaType::Series | MediaType::Anime)
                && scope.allows_library(l.id, l.media_type)
        })
        .map(|l| l.id.as_i64())
        .collect();
    if episodic_lib_ids.is_empty() {
        return Ok(Json(Value::Array(Vec::new())));
    }

    let cover_ctx = load_mediacover_ctx(&runtime, scope).await;

    // Fast path when ?tvdbId= is supplied: indexed lookup instead of scanning all targets.
    let target_ids: Vec<VersionTargetId> = if let Some(tvdb) = q.get_i32("tvdbId") {
        if tvdb <= 0 {
            return Ok(Json(Value::Array(Vec::new())));
        }
        let Some(item) = runtime
            .catalog
            .find_by_external_id(ExternalIdProvider::Tvdb, &tvdb.to_string())
            .await?
        else {
            return Ok(Json(Value::Array(Vec::new())));
        };
        if !matches!(item.media_type, MediaType::Series | MediaType::Anime) {
            return Ok(Json(Value::Array(Vec::new())));
        }
        list_targets_with_filter(
            &runtime,
            TargetListFilter {
                library_id: scope.library_id(),
                media_item_id: Some(item.id),
                ..Default::default()
            },
        )
        .await?
        .into_iter()
        .filter(|s| episodic_lib_ids.contains(&s.library_id.as_i64()))
        .map(|s| s.id)
        .collect()
    } else {
        list_scoped_targets(&runtime, scope)
            .await?
            .into_iter()
            .filter(|s| episodic_lib_ids.contains(&s.library_id.as_i64()))
            .map(|s| s.id)
            .collect()
    };

    let pairs = runtime
        .targets
        .load_arr_targets_batch(&target_ids, true)
        .await?;
    let mut out = Vec::with_capacity(pairs.len());
    for (detail, item) in pairs {
        if !matches!(item.media_type, MediaType::Series | MediaType::Anime) {
            continue;
        }
        out.push(series_to_arr_json(&detail, &item, &rf_map, &cover_ctx));
    }
    Ok(Json(Value::Array(out)))
}

pub async fn get_series(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireLibraryView(_principal): ArrRequireLibraryView,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    let (detail, item) =
        load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(id), false, "Series")
            .await?;
    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    let cover_ctx = load_mediacover_ctx(&runtime, scope).await;
    Ok(Json(series_to_arr_json(&detail, &item, &rf_map, &cover_ctx)))
}

pub async fn update_series_by_path(
    state: State<Arc<AppRuntime>>,
    scope: ArrScopeExt,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireLibraryManage(principal): ArrRequireLibraryManage,
    ArrId(id): ArrId,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    update_series_inner(state.0, scope.0, principal.user_id, audit_ctx, id, body).await
}

pub async fn update_series_from_body(
    state: State<Arc<AppRuntime>>,
    scope: ArrScopeExt,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireLibraryManage(principal): ArrRequireLibraryManage,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    let id = body
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| ArrError::bad_request("Missing series 'id'"))?;
    update_series_inner(state.0, scope.0, principal.user_id, audit_ctx, id, body).await
}

async fn update_series_inner(
    runtime: Arc<AppRuntime>,
    scope: ArrScope,
    actor_user_id: marquee_domain::UserId,
    audit_ctx: marquee_core::AuditContext,
    id: i64,
    body: Value,
) -> Result<Json<Value>, ArrError> {
    if !body.is_object() {
        return Err(ArrError::bad_request("Request body must be a JSON object"));
    }
    let (existing, _existing_item) =
        load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(id), false, "Series")
            .await?;

    let qp = validate_arr_quality_profile(&runtime, body.get("qualityProfileId"), false)
        .await?
        .map(Some);
    let monitored = body.get("monitored").and_then(Value::as_bool);
    let monitor_new_items = body
        .get("monitorNewItems")
        .and_then(Value::as_str)
        .map(|raw| match raw.to_ascii_lowercase().as_str() {
            "none" => MonitorNewItems::None,
            _ => MonitorNewItems::All,
        });
    let use_season_folders = body.get("seasonFolder").and_then(Value::as_bool);
    let tag_ids = validate_arr_tags_exist(&runtime, body.get("tags")).await?;

    if let Some(raw_st) = body.get("seriesType").and_then(Value::as_str) {
        let parsed = match raw_st.trim().to_ascii_lowercase().as_str() {
            "standard" => SeriesType::Standard,
            "daily" => SeriesType::Daily,
            "anime" => SeriesType::Anime,
            other => {
                return Err(ArrError::bad_request(format!(
                    "Invalid seriesType '{other}'; expected 'standard', 'daily', or 'anime'"
                )));
            }
        };
        let _ = runtime
            .catalog
            .update_media_item(
                existing.summary.media_item_id,
                UpdateMediaItemInput {
                    series_type: Some(parsed),
                    ..Default::default()
                },
            )
            .await?;
    }

    let mut updated = runtime
        .targets
        .update_target(
            VersionTargetId::new(id),
            UpdateVersionTargetInput {
                quality_profile_id: qp,
                monitored,
                monitor_new_items,
                use_season_folders,
                tag_ids,
                suppress_auto_move: scope.library_id().is_some(),
                ..Default::default()
            },
        )
        .await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(actor_user_id),
            "media.target_updated",
            None,
            audit_ctx,
            Some(json!({ "target_id": id, "media_type": "series", "via": "arr_v3" })),
        )
        .await;

    // Honor per-season monitoring updates sent by Sonarr/Seerr/Maintainerr clients on PUT /series.
    // Compare against the season aggregate (`any(monitored)`) and never re-enable a parent series
    // that the caller explicitly set to `monitored: false`.
    let allow_enable_target = monitored != Some(false);
    if let Some(seasons_arr) = body.get("seasons").and_then(Value::as_array) {
        for s_val in seasons_arr {
            if let (Some(sn), Some(s_mon)) = (
                s_val
                    .get("seasonNumber")
                    .and_then(Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok()),
                s_val.get("monitored").and_then(Value::as_bool),
            ) {
                let has_season_eps = updated.episodes.iter().any(|e| e.season_number == sn);
                let current_season_mon = updated
                    .episodes
                    .iter()
                    .any(|e| e.season_number == sn && e.monitored);
                if has_season_eps
                    && current_season_mon != s_mon
                    && let Ok(next) = runtime
                        .targets
                        .set_season_monitoring_with_parent_flag(
                            updated.summary.id,
                            sn,
                            s_mon,
                            allow_enable_target,
                        )
                        .await
                {
                    updated = next;
                }
            }
        }
    }

    let item = runtime
        .catalog
        .get_item(updated.summary.media_item_id)
        .await?;
    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    let cover_ctx = load_mediacover_ctx(&runtime, scope).await;
    Ok(Json(series_to_arr_json(&updated, &item, &rf_map, &cover_ctx)))
}

pub async fn delete_series(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireLibraryDelete(principal): ArrRequireLibraryDelete,
    ArrId(id): ArrId,
    q: ArrQuery,
) -> Result<StatusCode, ArrError> {
    let _ =
        load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(id), false, "Series")
            .await?;
    let delete_files = q.get_bool("deleteFiles").unwrap_or(false);
    let add_excl = q.get_bool("addImportExclusion").unwrap_or(false)
        || q.get_bool("addImportListExclusion").unwrap_or(false);
    // Delegate disk deletion to `TargetService::delete_target` so Read-Only Safe Mode,
    // Recycle Bin, empty-folder pruning, and spawn_blocking I/O are always enforced.
    runtime
        .targets
        .delete_target(VersionTargetId::new(id), delete_files, add_excl)
        .await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "media.target_deleted",
            None,
            audit_ctx,
            Some(json!({
                "target_id": id,
                "media_type": "series",
                "delete_files": delete_files,
                "add_exclusion": add_excl,
                "via": "arr_v3",
            })),
        )
        .await;
    Ok(StatusCode::OK)
}
