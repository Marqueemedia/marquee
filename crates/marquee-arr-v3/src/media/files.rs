//! Arr v3 `/moviefile` and `/episodefile` listing, detail, and deletion handlers.
//!
//! Owns projecting `MediaFileView` records into Radarr/Sonarr file DTOs and delegating deletions
//! to `TargetService::remove_media_file`. Does *not* own disk scanning, `ffprobe` inspection, or
//! physical file transfers (`marquee-core::scanner` / `importer`).
//! Invariant: requires `library.view` for reads, `library.delete` for removals, and verifies `ArrScope`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::{Json, extract::State, http::StatusCode};
use serde_json::Value;

use marquee_core::AppRuntime;
use marquee_domain::{EpisodeId, MediaFileId, MediaType, VersionTargetId};

use super::{
    episode_file_to_arr_json, join_abs_path, list_scoped_targets, load_scoped_target_and_item,
    movie_file_to_arr_json, root_folder_path_map,
};
use crate::{ArrError, ArrId, ArrPrincipal, ArrQuery, ArrRequireLibraryDelete, ArrScopeExt};

fn not_found_media_file(id: i64) -> ArrError {
    ArrError::not_found(format!("Media file {id} not found"))
}

pub async fn list_movie_files(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    if !scope.allows_media_type(MediaType::Movie) {
        return Ok(Json(Value::Array(Vec::new())));
    }
    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    let ruleset = runtime.quality.compiled_ruleset().await.ok();
    let movie_id = q.get_i64("movieId");
    let file_id_filter = q.get_i64_set("movieFileIds");

    let mut out = Vec::new();
    if let Some(mid) = movie_id {
        let (detail, item) =
            load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(mid), true, "Movie")
                .await?;
        let root = rf_map
            .get(&detail.summary.root_folder_id.as_i64())
            .cloned()
            .unwrap_or_default();
        let folder_abs = join_abs_path(&root, &detail.summary.folder_path);
        for f in &detail.files {
            if let Some(ref allow) = file_id_filter
                && !allow.contains(&f.id.as_i64())
            {
                continue;
            }
            out.push(movie_file_to_arr_json(
                f,
                detail.summary.id.as_i64(),
                &folder_abs,
                detail.summary.cutoff_met,
                item.original_language.as_deref(),
                ruleset.as_deref(),
            ));
        }
    } else {
        let movie_lib_ids: HashSet<i64> = libs
            .iter()
            .filter(|l| l.media_type == MediaType::Movie && scope.allows_library(l.id, l.media_type))
            .map(|l| l.id.as_i64())
            .collect();
        let summaries: Vec<_> = list_scoped_targets(&runtime, scope)
            .await?
            .into_iter()
            .filter(|s| movie_lib_ids.contains(&s.library_id.as_i64()))
            .collect();
        let tids: Vec<VersionTargetId> = summaries.iter().map(|s| s.id).collect();
        let media_ids: Vec<_> = summaries.iter().map(|s| s.media_item_id).collect();
        let files_map = runtime.targets.list_media_files_for_targets(&tids).await?;
        let lang_map = runtime
            .targets
            .original_languages_for_media_ids(&media_ids)
            .await?;
        for s in summaries {
            let root = rf_map
                .get(&s.root_folder_id.as_i64())
                .cloned()
                .unwrap_or_default();
            let folder_abs = join_abs_path(&root, &s.folder_path);
            let orig_lang = lang_map.get(&s.media_item_id).map(String::as_str);
            if let Some(files) = files_map.get(&s.id) {
                for f in files {
                    if let Some(ref allow) = file_id_filter
                        && !allow.contains(&f.id.as_i64())
                    {
                        continue;
                    }
                    out.push(movie_file_to_arr_json(
                        f,
                        s.id.as_i64(),
                        &folder_abs,
                        s.cutoff_met,
                        orig_lang,
                        ruleset.as_deref(),
                    ));
                }
            }
        }
    }
    Ok(Json(Value::Array(out)))
}

pub async fn get_movie_file(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let file = runtime
        .targets
        .get_media_file(MediaFileId::new(id))
        .await
        .map_err(|_| not_found_media_file(id))?;
    let (target, item) = load_scoped_target_and_item(
        &runtime,
        scope,
        file.version_target_id,
        true,
        "Media file",
    )
    .await
    .map_err(|_| not_found_media_file(id))?;
    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    let ruleset = runtime.quality.compiled_ruleset().await.ok();
    let root = rf_map
        .get(&target.summary.root_folder_id.as_i64())
        .cloned()
        .unwrap_or_default();
    let folder_abs = join_abs_path(&root, &target.summary.folder_path);
    Ok(Json(movie_file_to_arr_json(
        &file,
        target.summary.id.as_i64(),
        &folder_abs,
        target.summary.cutoff_met,
        item.original_language.as_deref(),
        ruleset.as_deref(),
    )))
}

pub async fn delete_movie_file(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireLibraryDelete(_principal): ArrRequireLibraryDelete,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    let file = runtime
        .targets
        .get_media_file(MediaFileId::new(id))
        .await
        .map_err(|_| not_found_media_file(id))?;
    let _ = load_scoped_target_and_item(
        &runtime,
        scope,
        file.version_target_id,
        true,
        "Media file",
    )
    .await
    .map_err(|_| not_found_media_file(id))?;
    runtime
        .targets
        .remove_media_file(MediaFileId::new(id))
        .await?;
    Ok(StatusCode::OK)
}

pub async fn list_episode_files(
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
    let ruleset = runtime.quality.compiled_ruleset().await.ok();
    let series_id = q.get_i64("seriesId");
    let file_id_filter = q.get_i64_set("episodeFileIds");

    let mut out = Vec::new();
    if let Some(sid) = series_id {
        let (detail, item) = load_scoped_target_and_item(
            &runtime,
            scope,
            VersionTargetId::new(sid),
            false,
            "Series",
        )
        .await?;
        let root = rf_map
            .get(&detail.summary.root_folder_id.as_i64())
            .cloned()
            .unwrap_or_default();
        let folder_abs = join_abs_path(&root, &detail.summary.folder_path);
        let ep_season: HashMap<i64, i32> = detail
            .episodes
            .iter()
            .map(|e| (e.episode_id.as_i64(), e.season_number))
            .collect();
        for f in &detail.files {
            if let Some(ref allow) = file_id_filter
                && !allow.contains(&f.id.as_i64())
            {
                continue;
            }
            let season_num = f
                .episode_ids
                .first()
                .and_then(|eid| ep_season.get(&eid.as_i64()).copied())
                .unwrap_or(1);
            out.push(episode_file_to_arr_json(
                f,
                detail.summary.id.as_i64(),
                season_num,
                &folder_abs,
                detail.summary.cutoff_met,
                item.original_language.as_deref(),
                ruleset.as_deref(),
            ));
        }
    } else {
        let episodic_lib_ids: HashSet<i64> = libs
            .iter()
            .filter(|l| {
                matches!(l.media_type, MediaType::Series | MediaType::Anime)
                    && scope.allows_library(l.id, l.media_type)
            })
            .map(|l| l.id.as_i64())
            .collect();
        let summaries: Vec<_> = list_scoped_targets(&runtime, scope)
            .await?
            .into_iter()
            .filter(|s| episodic_lib_ids.contains(&s.library_id.as_i64()))
            .collect();
        let tids: Vec<VersionTargetId> = summaries.iter().map(|s| s.id).collect();
        let files_map = runtime.targets.list_media_files_for_targets(&tids).await?;
        let mut first_ep_ids: Vec<EpisodeId> = Vec::new();
        for s in &summaries {
            if let Some(files) = files_map.get(&s.id) {
                for f in files {
                    if file_id_filter
                        .as_ref()
                        .is_none_or(|allow| allow.contains(&f.id.as_i64()))
                        && let Some(&eid) = f.episode_ids.first()
                    {
                        first_ep_ids.push(eid);
                    }
                }
            }
        }
        let ep_season_map = runtime.targets.episode_seasons_batch(&first_ep_ids).await?;
        let media_ids: Vec<_> = summaries.iter().map(|s| s.media_item_id).collect();
        let lang_map = runtime
            .targets
            .original_languages_for_media_ids(&media_ids)
            .await?;
        for s in summaries {
            let Some(files) = files_map.get(&s.id) else {
                continue;
            };
            let root = rf_map
                .get(&s.root_folder_id.as_i64())
                .cloned()
                .unwrap_or_default();
            let folder_abs = join_abs_path(&root, &s.folder_path);
            let orig_lang = lang_map.get(&s.media_item_id).map(String::as_str);
            for f in files {
                if let Some(ref allow) = file_id_filter
                    && !allow.contains(&f.id.as_i64())
                {
                    continue;
                }
                let season_num = f
                    .episode_ids
                    .first()
                    .and_then(|eid| ep_season_map.get(eid).copied())
                    .unwrap_or(1);
                out.push(episode_file_to_arr_json(
                    f,
                    s.id.as_i64(),
                    season_num,
                    &folder_abs,
                    s.cutoff_met,
                    orig_lang,
                    ruleset.as_deref(),
                ));
            }
        }
    }
    Ok(Json(Value::Array(out)))
}

pub async fn get_episode_file(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let file = runtime
        .targets
        .get_media_file(MediaFileId::new(id))
        .await
        .map_err(|_| not_found_media_file(id))?;
    let (target, item) = load_scoped_target_and_item(
        &runtime,
        scope,
        file.version_target_id,
        false,
        "Media file",
    )
    .await
    .map_err(|_| not_found_media_file(id))?;
    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    let ruleset = runtime.quality.compiled_ruleset().await.ok();
    let root = rf_map
        .get(&target.summary.root_folder_id.as_i64())
        .cloned()
        .unwrap_or_default();
    let folder_abs = join_abs_path(&root, &target.summary.folder_path);
    let season_num = file
        .episode_ids
        .first()
        .and_then(|eid| {
            target
                .episodes
                .iter()
                .find(|e| e.episode_id == *eid)
                .map(|e| e.season_number)
        })
        .unwrap_or(1);
    Ok(Json(episode_file_to_arr_json(
        &file,
        target.summary.id.as_i64(),
        season_num,
        &folder_abs,
        target.summary.cutoff_met,
        item.original_language.as_deref(),
        ruleset.as_deref(),
    )))
}

pub async fn delete_episode_file(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireLibraryDelete(_principal): ArrRequireLibraryDelete,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    let file = runtime
        .targets
        .get_media_file(MediaFileId::new(id))
        .await
        .map_err(|_| not_found_media_file(id))?;
    let _ = load_scoped_target_and_item(
        &runtime,
        scope,
        file.version_target_id,
        false,
        "Media file",
    )
    .await
    .map_err(|_| not_found_media_file(id))?;
    runtime
        .targets
        .remove_media_file(MediaFileId::new(id))
        .await?;
    Ok(StatusCode::OK)
}

const MAX_BULK_FILE_IDS: usize = 200;

fn parse_bulk_file_ids(body: &Value, field: &str) -> Result<Vec<i64>, ArrError> {
    let ids: Vec<i64> = body
        .get(field)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_i64)
                .filter(|&v| v > 0)
                .collect()
        })
        .unwrap_or_default();
    if ids.is_empty() {
        return Err(ArrError::bad_request(format!(
            "{field} must be a non-empty array"
        )));
    }
    if ids.len() > MAX_BULK_FILE_IDS {
        return Err(ArrError::bad_request(format!(
            "{field} cannot exceed {MAX_BULK_FILE_IDS} entries"
        )));
    }
    Ok(ids)
}

/// `DELETE /moviefile/bulk`
pub async fn bulk_delete_movie_files(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireLibraryDelete(_principal): ArrRequireLibraryDelete,
    Json(body): Json<Value>,
) -> Result<StatusCode, ArrError> {
    let ids = parse_bulk_file_ids(&body, "movieFileIds")?;
    let mut validated = Vec::with_capacity(ids.len());
    let mut seen = HashSet::with_capacity(ids.len());
    for id in ids {
        if !seen.insert(id) {
            continue;
        }
        let file = runtime
            .targets
            .get_media_file(MediaFileId::new(id))
            .await
            .map_err(|_| not_found_media_file(id))?;
        let _ = load_scoped_target_and_item(
            &runtime,
            scope,
            file.version_target_id,
            true,
            "Media file",
        )
        .await
        .map_err(|_| not_found_media_file(id))?;
        validated.push(MediaFileId::new(id));
    }
    for fid in validated {
        runtime.targets.remove_media_file(fid).await?;
    }
    Ok(StatusCode::OK)
}

/// `DELETE /episodefile/bulk`
pub async fn bulk_delete_episode_files(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireLibraryDelete(_principal): ArrRequireLibraryDelete,
    Json(body): Json<Value>,
) -> Result<StatusCode, ArrError> {
    let ids = parse_bulk_file_ids(&body, "episodeFileIds")?;
    let mut validated = Vec::with_capacity(ids.len());
    let mut seen = HashSet::with_capacity(ids.len());
    for id in ids {
        if !seen.insert(id) {
            continue;
        }
        let file = runtime
            .targets
            .get_media_file(MediaFileId::new(id))
            .await
            .map_err(|_| not_found_media_file(id))?;
        let _ = load_scoped_target_and_item(
            &runtime,
            scope,
            file.version_target_id,
            false,
            "Media file",
        )
        .await
        .map_err(|_| not_found_media_file(id))?;
        validated.push(MediaFileId::new(id));
    }
    for fid in validated {
        runtime.targets.remove_media_file(fid).await?;
    }
    Ok(StatusCode::OK)
}

/// `GET /extrafile` (returns empty list; Marquee tracks sidecars separately from Arr extra files).
pub async fn list_extra_files(
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    Ok(Json(Value::Array(Vec::new())))
}
