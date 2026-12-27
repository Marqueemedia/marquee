//! Arr v3 `/manualimport` preview handler delegating to `AcquisitionService`.
//!
//! Owns mapping Arr manual-import folder/downloadId requests into Marquee's manual-import candidate
//! inspection DTOs. Does *not* perform filesystem transfers or DB imports directly (`marquee-core`).
//! Invariant: pure DTO translation; zero direct SeaORM queries.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path};
use std::sync::Arc;

use axum::extract::State;
use axum::Json;
use serde_json::{Value, json};

use marquee_core::{
    AppRuntime, AuditContext, AuthPrincipal, ImportFileRequest, ImportMode,
};
use marquee_domain::quality::ScoreContext;
use marquee_domain::{EpisodeId, MediaType, QualityProfileId, VersionTargetId};

use crate::media::{
    arr_languages_from_parsed, arr_quality_payload, format_target_episodes_arr,
    load_mediacover_ctx, load_scoped_target_and_item, load_target_detail_and_item_map,
    movie_to_arr_json, series_to_arr_json,
};
use crate::quality::arr_custom_formats_for_parsed;
use crate::{
    ArrAuditContext, ArrError, ArrPrincipal, ArrQuery, ArrRequireLibraryManage, ArrScope,
    ArrScopeExt,
};

use super::{MAX_COMMAND_TARGET_IDS, load_target_scope_map_for_ids};

const MAX_MANUAL_IMPORT_PATH_LEN: usize = 4096;

fn validate_manual_import_path(raw: &str) -> Result<&Path, ArrError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_MANUAL_IMPORT_PATH_LEN
        || trimmed.chars().any(char::is_control)
    {
        return Err(ArrError::bad_request(
            "path must be a non-empty string without control characters",
        ));
    }
    let path = Path::new(trimmed);
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(ArrError::bad_request(
            "path must be an absolute path without '..' components",
        ));
    }
    Ok(path)
}

pub async fn manual_import_scan(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    query: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.manage")?;
    let download_id_param = query.get_non_empty_str("downloadId").map(str::to_string);
    let mut resolved_folder: Option<String> = query.get_non_empty_str("folder").map(str::to_string);
    let mut queue_target_id: Option<VersionTargetId> = None;

    if resolved_folder.is_none()
        && let Some(ref dl_id) = download_id_param
    {
        let queue = runtime.acquisition.list_queue().await?;
        let matched = queue.into_iter().find(|entry| {
            entry.item.external_id.eq_ignore_ascii_case(dl_id)
                || entry
                    .tracked_download
                    .as_ref()
                    .is_some_and(|td| td.id.as_i64().to_string() == *dl_id)
        });
        let Some(entry) = matched else {
            return Err(ArrError::not_found(format!(
                "Queue item for downloadId '{dl_id}' not found"
            )));
        };
        if let Some(ref td) = entry.tracked_download
            && let Some(tid) = td.version_target_id
        {
            if scope != ArrScope::Unified {
                let sm = load_target_scope_map_for_ids(&runtime, std::iter::once(tid)).await?;
                if !sm
                    .get(&tid.as_i64())
                    .is_some_and(|&(lib_id, mt)| scope.allows_library(lib_id, mt))
                {
                    return Err(ArrError::not_found(format!(
                        "Queue item for downloadId '{dl_id}' not found"
                    )));
                }
            }
            queue_target_id = Some(tid);
        }
        resolved_folder = entry
            .item
            .mapped_output_path
            .or(entry.item.remote_output_path)
            .filter(|p| !p.trim().is_empty());
    }

    let folder = resolved_folder.ok_or_else(|| {
        ArrError::bad_request("Query parameter 'folder' or valid 'downloadId' is required")
    })?;
    let folder_path = validate_manual_import_path(&folder)?;
    runtime
        .ensure_path_within_configured_roots(
            &principal,
            folder_path,
            "Scanning paths outside configured library root folders or remote path mappings requires system.settings permission",
        )
        .await?;
    let movie_id = query.get_i64("movieId").filter(|&id| id > 0);
    let series_id = query.get_i64("seriesId").filter(|&id| id > 0);
    let target_id = if let Some(mid) = movie_id {
        let _ = load_scoped_target_and_item(
            &runtime,
            scope,
            VersionTargetId::new(mid),
            true,
            "Movie",
        )
        .await?;
        Some(VersionTargetId::new(mid))
    } else if let Some(sid) = series_id {
        let _ = load_scoped_target_and_item(
            &runtime,
            scope,
            VersionTargetId::new(sid),
            false,
            "Series",
        )
        .await?;
        Some(VersionTargetId::new(sid))
    } else {
        queue_target_id
    };
    let filter_existing = query.get_bool("filterExistingFiles").unwrap_or(true);

    let mut candidates = runtime
        .importer
        .scan_manual_import(std::path::Path::new(&folder), target_id, filter_existing)
        .await?;

    let target_map = load_target_scope_map_for_ids(
        &runtime,
        candidates.iter().filter_map(|c| c.version_target_id),
    )
    .await?;

    if scope != ArrScope::Unified {
        candidates.retain(|c| match c.version_target_id {
            Some(tid) => target_map
                .get(&tid.as_i64())
                .is_some_and(|&(lib_id, mt)| scope.allows_library(lib_id, mt)),
            None => true,
        });
    }

    let (detail_map, rf_map) = load_target_detail_and_item_map(
        &runtime,
        candidates.iter().filter_map(|c| c.version_target_id),
    )
    .await?;
    let cover_ctx = load_mediacover_ctx(&runtime, scope).await;
    let mut profile_scores_map: HashMap<QualityProfileId, HashMap<i64, i32>> = HashMap::new();
    let distinct_pids: HashSet<QualityProfileId> = detail_map
        .values()
        .filter_map(|(detail, _)| detail.summary.quality_profile_id)
        .collect();
    for pid in distinct_pids {
        if let Ok(profile) = runtime.quality.get_profile(pid).await
            && !profile.simple_config.as_ref().is_some_and(|c| c.enabled)
        {
            let scores: HashMap<i64, i32> = profile
                .format_scores
                .into_iter()
                .map(|(cf_id, score)| (cf_id.as_i64(), score))
                .collect();
            profile_scores_map.insert(pid, scores);
        }
    }

    let items: Vec<Value> = candidates
        .into_iter()
        .enumerate()
        .map(|(idx, c)| {
            let rejections: Vec<Value> = c
                .rejections
                .into_iter()
                .map(|r| json!({ "reason": r, "type": "permanent" }))
                .collect();
            let tid_opt = c.version_target_id.map(|t| t.as_i64());
            let media_type = tid_opt
                .and_then(|tid| target_map.get(&tid).map(|&(_, mt)| mt));
            let movie_id = match media_type {
                Some(MediaType::Movie) => tid_opt,
                _ => None,
            };
            let series_id = match media_type {
                Some(MediaType::Series | MediaType::Anime) => tid_opt,
                _ => None,
            };
            let folder_name = Path::new(&c.path)
                .parent()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();

            let episodes_json: Vec<Value> = if let Some(tid) = tid_opt
                && let Some((detail, item)) = detail_map.get(&tid)
                && !c.episode_ids.is_empty()
            {
                let ep_filter: HashSet<i64> = c.episode_ids.iter().map(|e| e.as_i64()).collect();
                let rich = format_target_episodes_arr(
                    detail,
                    item,
                    None,
                    Some(&ep_filter),
                    None,
                    false,
                    None,
                    None,
                    None,
                    None,
                );
                if rich.is_empty() {
                    c.episode_ids.iter().map(|e| json!({ "id": e.as_i64() })).collect()
                } else {
                    rich
                }
            } else {
                c.episode_ids.iter().map(|e| json!({ "id": e.as_i64() })).collect()
            };

            let cf_ctx = ScoreContext {
                size_bytes: Some(c.size_bytes),
                original_language: tid_opt
                    .and_then(|tid| detail_map.get(&tid))
                    .and_then(|(_, item)| item.original_language.as_deref()),
                ..Default::default()
            };
            let matched_cfs = arr_custom_formats_for_parsed(
                &c.name,
                &c.parsed,
                &cf_ctx,
                cover_ctx.ruleset.as_deref(),
            );
            let cf_score: i32 = tid_opt
                .and_then(|tid| detail_map.get(&tid))
                .and_then(|(detail, _)| detail.summary.quality_profile_id)
                .and_then(|pid| profile_scores_map.get(&pid))
                .map(|scores| {
                    matched_cfs
                        .iter()
                        .filter_map(|cf| cf.get("id").and_then(Value::as_i64))
                        .filter_map(|id| scores.get(&id).copied())
                        .fold(0i32, i32::saturating_add)
                })
                .unwrap_or(0);
            let mut obj = json!({
                "id": (idx as i64) + 1,
                "path": c.path,
                "relativePath": c.relative_path,
                "folderName": folder_name,
                "name": c.name,
                "size": c.size_bytes,
                "movieId": movie_id,
                "seriesId": series_id,
                "seasonNumber": c.parsed.season,
                "episodes": episodes_json,
                "languages": arr_languages_from_parsed(&c.parsed),
                "quality": arr_quality_payload(Some(&c.quality)),
                "customFormats": matched_cfs,
                "customFormatScore": cf_score,
                "indexerFlags": 0,
                "releaseGroup": c.parsed.release_group,
                "rejections": rejections,
            });
            if let Some(map) = obj.as_object_mut() {
                if let Some(ref dl_id) = download_id_param {
                    map.insert("downloadId".to_string(), json!(dl_id));
                }
                if let Some(tid) = tid_opt
                    && let Some((detail, item)) = detail_map.get(&tid)
                {
                    if movie_id.is_some() {
                        map.insert(
                            "movie".to_string(),
                            movie_to_arr_json(detail, item, &rf_map, &cover_ctx),
                        );
                    } else if series_id.is_some() {
                        map.insert(
                            "series".to_string(),
                            series_to_arr_json(detail, item, &rf_map, &cover_ctx),
                        );
                    }
                }
            }
            obj
        })
        .collect();
    Ok(Json(Value::Array(items)))
}

fn parse_import_mode(raw: Option<&str>) -> Result<ImportMode, ArrError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(ImportMode::Auto);
    };
    if s.eq_ignore_ascii_case("copy") {
        Ok(ImportMode::Copy)
    } else if s.eq_ignore_ascii_case("move") {
        Ok(ImportMode::Move)
    } else if s.eq_ignore_ascii_case("auto") {
        Ok(ImportMode::Auto)
    } else {
        Err(ArrError::bad_request(format!(
            "Invalid importMode '{s}'; expected 'Auto', 'Move', or 'Copy'"
        )))
    }
}

pub(super) async fn execute_manual_import_batch(
    runtime: &AppRuntime,
    scope: ArrScope,
    audit_ctx: AuditContext,
    principal: &AuthPrincipal,
    items: Vec<&Value>,
    default_import_mode: Option<&str>,
) -> Result<Vec<Value>, ArrError> {
    principal.require_permission("library.manage")?;
    if items.len() > MAX_COMMAND_TARGET_IDS {
        return Err(ArrError::bad_request(format!(
            "Manual import batch cannot exceed {MAX_COMMAND_TARGET_IDS} items"
        )));
    }
    let fallback_mode = parse_import_mode(default_import_mode)?;

    let mut validated_requests = Vec::with_capacity(items.len());
    for item in items {
        let obj = item
            .as_object()
            .ok_or_else(|| ArrError::bad_request("Each manual import item must be an object"))?;
        let path = obj
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ArrError::bad_request("path is required"))?;
        let source_path = validate_manual_import_path(path)?;
        let movie_id = obj
            .get("movieId")
            .and_then(Value::as_i64)
            .filter(|&id| id > 0);
        let series_id = obj
            .get("seriesId")
            .and_then(Value::as_i64)
            .filter(|&id| id > 0);
        let (target_id, is_movie) = match (movie_id, series_id) {
            (Some(mid), Some(sid)) => {
                if mid != sid {
                    return Err(ArrError::bad_request(
                        "Conflicting movieId and seriesId in manual import item",
                    ));
                }
                let expect_movie = match scope {
                    ArrScope::Radarr => true,
                    ArrScope::Sonarr => false,
                    _ => {
                        let scope_map = load_target_scope_map_for_ids(
                            runtime,
                            std::iter::once(VersionTargetId::new(mid)),
                        )
                        .await?;
                        scope_map
                            .get(&mid)
                            .map(|&(_, mt)| mt == MediaType::Movie)
                            .unwrap_or(true)
                    }
                };
                (mid, expect_movie)
            }
            (Some(mid), None) => (mid, true),
            (None, Some(sid)) => (sid, false),
            (None, None) => {
                return Err(ArrError::bad_request("movieId or seriesId is required"));
            }
        };
        let _ = load_scoped_target_and_item(
            runtime,
            scope,
            VersionTargetId::new(target_id),
            is_movie,
            if is_movie { "Movie" } else { "Series" },
        )
        .await?;
        let episode_ids: Vec<EpisodeId> = obj
            .get("episodeIds")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_i64)
                    .filter(|&id| id > 0)
                    .map(EpisodeId::new)
                    .collect()
            })
            .unwrap_or_default();
        if episode_ids.len() > 500 {
            return Err(ArrError::bad_request(
                "episodeIds cannot exceed 500 entries",
            ));
        }
        let mode = match obj.get("importMode") {
            None | Some(Value::Null) => fallback_mode,
            Some(v) => {
                let raw = v.as_str().ok_or_else(|| {
                    ArrError::bad_request("importMode must be 'Auto', 'Move', or 'Copy'")
                })?;
                parse_import_mode(Some(raw))?
            }
        };
        let replace_existing = obj
            .get("replaceExisting")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        if replace_existing || matches!(mode, ImportMode::Move | ImportMode::Auto) {
            principal.require_permission("library.delete")?;
        }
        runtime
            .ensure_path_within_configured_roots(
                principal,
                source_path,
                "Importing files outside configured library root folders or remote path mappings requires system.settings permission",
            )
            .await?;
        validated_requests.push((
            target_id,
            is_movie,
            ImportFileRequest {
                source_path: source_path.to_path_buf(),
                version_target_id: VersionTargetId::new(target_id),
                episode_ids,
                mode,
                replace_existing,
                tracked_download_id: None,
                source_title: obj
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                protocol: None,
                indexer_name: None,
                download_client_name: None,
            },
        ));
    }

    let mut results = Vec::with_capacity(validated_requests.len());
    for (target_id, is_movie, req) in validated_requests {
        let res = runtime.importer.import_file(req).await?;
        results.push(json!({
            "path": res.destination_path.to_string_lossy(),
            "relativePath": res.relative_path,
            "movieId": if is_movie { Some(target_id) } else { None },
            "seriesId": if is_movie { None } else { Some(target_id) },
            "mediaFileId": res.media_file.id.as_i64(),
        }));
    }
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "media.manual_import",
            None,
            audit_ctx,
            Some(json!({ "count": results.len(), "via": "arr_v3", "scope": scope.scope_tag() })),
        )
        .await;
    Ok(results)
}

pub async fn manual_import_execute(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireLibraryManage(principal): ArrRequireLibraryManage,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    let items: Vec<&Value> = if let Some(arr) = body.as_array() {
        arr.iter().collect()
    } else if body.is_object() {
        vec![&body]
    } else {
        return Err(ArrError::bad_request(
            "Expected JSON array or object for manual import",
        ));
    };
    let results =
        execute_manual_import_batch(&runtime, scope, audit_ctx, &principal, items, None).await?;
    Ok(Json(Value::Array(results)))
}

pub async fn rename_preview(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    query: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.manage")?;
    let (target_id, is_movie) = if let Some(mid) = query.get_i64("movieId").filter(|&id| id > 0) {
        (mid, true)
    } else if let Some(sid) = query.get_i64("seriesId").filter(|&id| id > 0) {
        (sid, false)
    } else {
        return Err(ArrError::bad_request(
            "Query parameter 'movieId' or 'seriesId' is required",
        ));
    };
    let _ = load_scoped_target_and_item(
        &runtime,
        scope,
        VersionTargetId::new(target_id),
        is_movie,
        if is_movie { "Movie" } else { "Series" },
    )
    .await?;

    let previews = runtime
        .importer
        .preview_organize(VersionTargetId::new(target_id))
        .await?;
    let items: Vec<Value> = previews
        .into_iter()
        .filter(|p| p.changed)
        .map(|p| {
            json!({
                "movieId": if is_movie { Some(target_id) } else { None },
                "seriesId": if !is_movie { Some(target_id) } else { None },
                "movieFileId": if is_movie { Some(p.media_file_id.as_i64()) } else { None },
                "episodeFileId": if !is_movie { Some(p.media_file_id.as_i64()) } else { None },
                "existingPath": p.current_relative_path,
                "newPath": p.proposed_relative_path,
            })
        })
        .collect();
    Ok(Json(Value::Array(items)))
}
