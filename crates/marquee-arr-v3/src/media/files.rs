use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::Value;

use marquee_core::AppRuntime;
use marquee_domain::{MediaFileId, MediaType, VersionTargetId};

use super::{
    episode_file_to_arr_json, join_abs_path, list_scoped_targets, load_scoped_target_and_item,
    movie_file_to_arr_json, parse_csv_i64_set, root_folder_path_map,
};
use crate::{ArrError, ArrId, ArrPrincipal, ArrScopeExt};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MovieFileListQuery {
    pub movie_id: Option<i64>,
    pub movie_file_ids: Option<String>,
}

pub async fn list_movie_files(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Query(q): Query<MovieFileListQuery>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    if !scope.allows_media_type(MediaType::Movie) {
        return Ok(Json(Value::Array(Vec::new())));
    }
    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    let file_id_filter = parse_csv_i64_set(q.movie_file_ids.as_deref());

    let mut out = Vec::new();
    if let Some(mid) = q.movie_id {
        let (detail, _) =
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
        let files_map = runtime.targets.list_media_files_for_targets(&tids).await?;
        for s in summaries {
            let root = rf_map
                .get(&s.root_folder_id.as_i64())
                .cloned()
                .unwrap_or_default();
            let folder_abs = join_abs_path(&root, &s.folder_path);
            if let Some(files) = files_map.get(&s.id) {
                for f in files {
                    if let Some(ref allow) = file_id_filter
                        && !allow.contains(&f.id.as_i64())
                    {
                        continue;
                    }
                    out.push(movie_file_to_arr_json(f, s.id.as_i64(), &folder_abs));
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
        .await?;
    let (target, _) = load_scoped_target_and_item(
        &runtime,
        scope,
        file.version_target_id,
        true,
        "Movie file",
    )
    .await?;
    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    let root = rf_map
        .get(&target.summary.root_folder_id.as_i64())
        .cloned()
        .unwrap_or_default();
    let folder_abs = join_abs_path(&root, &target.summary.folder_path);
    Ok(Json(movie_file_to_arr_json(
        &file,
        target.summary.id.as_i64(),
        &folder_abs,
    )))
}

pub async fn delete_movie_file(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    principal.require_permission("library.delete")?;
    let file = runtime
        .targets
        .get_media_file(MediaFileId::new(id))
        .await?;
    let _ = load_scoped_target_and_item(
        &runtime,
        scope,
        file.version_target_id,
        true,
        "Movie file",
    )
    .await?;
    runtime
        .targets
        .remove_media_file(MediaFileId::new(id))
        .await?;
    Ok(StatusCode::OK)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpisodeFileListQuery {
    pub series_id: Option<i64>,
    pub episode_file_ids: Option<String>,
}

pub async fn list_episode_files(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Query(q): Query<EpisodeFileListQuery>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    if !scope.allows_media_type(MediaType::Series) {
        return Ok(Json(Value::Array(Vec::new())));
    }
    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    let file_id_filter = parse_csv_i64_set(q.episode_file_ids.as_deref());

    let mut out = Vec::new();
    if let Some(sid) = q.series_id {
        let (detail, _) = load_scoped_target_and_item(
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
        for s in summaries {
            let Some(files) = files_map.get(&s.id) else {
                continue;
            };
            let matching_files: Vec<_> = files
                .iter()
                .filter(|f| {
                    file_id_filter
                        .as_ref()
                        .is_none_or(|allow| allow.contains(&f.id.as_i64()))
                })
                .collect();
            if matching_files.is_empty() {
                continue;
            }
            let ep_season: HashMap<i64, i32> = runtime
                .targets
                .get_target(s.id)
                .await
                .map(|detail| {
                    detail
                        .episodes
                        .into_iter()
                        .map(|e| (e.episode_id.as_i64(), e.season_number))
                        .collect()
                })
                .unwrap_or_default();
            let root = rf_map
                .get(&s.root_folder_id.as_i64())
                .cloned()
                .unwrap_or_default();
            let folder_abs = join_abs_path(&root, &s.folder_path);
            for f in matching_files {
                let season_num = f
                    .episode_ids
                    .first()
                    .and_then(|eid| ep_season.get(&eid.as_i64()).copied())
                    .unwrap_or(1);
                out.push(episode_file_to_arr_json(
                    f,
                    s.id.as_i64(),
                    season_num,
                    &folder_abs,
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
        .await?;
    let (target, _) = load_scoped_target_and_item(
        &runtime,
        scope,
        file.version_target_id,
        false,
        "Episode file",
    )
    .await?;
    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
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
    )))
}

pub async fn delete_episode_file(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    principal.require_permission("library.delete")?;
    let file = runtime
        .targets
        .get_media_file(MediaFileId::new(id))
        .await?;
    let _ = load_scoped_target_and_item(
        &runtime,
        scope,
        file.version_target_id,
        false,
        "Episode file",
    )
    .await?;
    runtime
        .targets
        .remove_media_file(MediaFileId::new(id))
        .await?;
    Ok(StatusCode::OK)
}
