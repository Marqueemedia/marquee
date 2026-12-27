//! Arr v3 `/movie` and `/movie/editor` CRUD and bulk-edit handlers.
//!
//! Owns translating Radarr movie list/get/add/update/delete/bulk payloads (including `?tmdbId=`
//! fast-path lookups and `addOptions.searchForMovie` job dispatch) into `marquee-core` service calls.
//! Does *not* own series endpoints (`media/series.rs`) or direct DB queries (`marquee-core`).
//! Invariant: enforces `ArrScope` movie-library isolation, `library.*` + `queue.manage` RBAC, and `MAX_EDITOR_IDS` (200).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use axum::{Json, extract::State, http::StatusCode};
use serde_json::{Value, json};

use marquee_core::jobs::target_search_dedup_key;
use marquee_core::{
    AppRuntime, CreateVersionTargetInput, EnqueueJobRequest, JOB_TARGET_SEARCH, TargetListFilter,
    UpdateVersionTargetInput, UpsertMovieInput,
};
use marquee_domain::{
    ExternalIdProvider, MediaType, MinimumAvailability, MonitorPreset, QualityProfileId,
    QueueClass, SourceKind, TagId, VersionTargetId,
};

use super::{
    load_mediacover_ctx, derive_root_and_folder_from_path, ext_id_int, list_scoped_targets,
    list_targets_with_filter, load_scoped_target_and_item, movie_to_arr_json,
    resolve_exact_scoped_root_folder, resolve_routed_target_placement,
    resolve_scoped_root_folder, root_folder_path_map,
};
use crate::{
    ArrError, ArrId, ArrPrincipal, ArrQuery, ArrRequireLibraryDelete, ArrRequireLibraryManage,
    ArrScope, ArrScopeExt,
};

const MAX_EDITOR_IDS: usize = 200;
const METADATA_SYNC_TIMEOUT_SECS: u64 = 10;

pub async fn list_movies(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: crate::ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    if !scope.allows_media_type(MediaType::Movie) {
        return Ok(Json(Value::Array(Vec::new())));
    }
    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    let movie_lib_ids: HashSet<i64> = libs
        .iter()
        .filter(|l| l.media_type == MediaType::Movie && scope.allows_library(l.id, l.media_type))
        .map(|l| l.id.as_i64())
        .collect();
    if movie_lib_ids.is_empty() {
        return Ok(Json(Value::Array(Vec::new())));
    }

    let cover_ctx = load_mediacover_ctx(&runtime, scope).await;

    // Fast path when ?tmdbId= is supplied (common Seerr/Bazarr/Maintainerr lookup):
    // resolve the single MediaItemId via indexed external ID instead of scanning all targets.
    let target_ids: Vec<VersionTargetId> = if let Some(tid) = q.get_i32("tmdbId") {
        if tid <= 0 {
            return Ok(Json(Value::Array(Vec::new())));
        }
        let Some(item) = runtime
            .catalog
            .find_by_external_id(ExternalIdProvider::TmdbMovie, &tid.to_string())
            .await?
        else {
            return Ok(Json(Value::Array(Vec::new())));
        };
        if item.media_type != MediaType::Movie {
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
        .filter(|s| movie_lib_ids.contains(&s.library_id.as_i64()))
        .map(|s| s.id)
        .collect()
    } else {
        list_scoped_targets(&runtime, scope)
            .await?
            .into_iter()
            .filter(|s| movie_lib_ids.contains(&s.library_id.as_i64()))
            .map(|s| s.id)
            .collect()
    };

    let pairs = runtime
        .targets
        .load_arr_targets_batch(&target_ids, false)
        .await?;
    let mut out = Vec::with_capacity(pairs.len());
    for (detail, item) in pairs {
        if item.media_type != MediaType::Movie {
            continue;
        }
        out.push(movie_to_arr_json(&detail, &item, &rf_map, &cover_ctx));
    }
    Ok(Json(Value::Array(out)))
}

pub async fn get_movie(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let (detail, item) =
        load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(id), true, "Movie")
            .await?;
    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    let cover_ctx = load_mediacover_ctx(&runtime, scope).await;
    Ok(Json(movie_to_arr_json(&detail, &item, &rf_map, &cover_ctx)))
}

pub async fn add_movie(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireLibraryManage(principal): ArrRequireLibraryManage,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    let search_for_movie = body
        .get("addOptions")
        .and_then(|o| o.get("searchForMovie"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if search_for_movie {
        principal.require_permission("queue.manage")?;
    }
    if !scope.allows_media_type(MediaType::Movie) {
        return Err(ArrError::bad_request(
            "This Arr endpoint is not a Radarr/movie scope",
        ));
    }
    let raw_req_root = body
        .get("rootFolderPath")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let raw_path = body
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let (derived_root, derived_folder) = if let Some(path_str) = raw_path {
        if raw_req_root.is_none() {
            match derive_root_and_folder_from_path(&runtime, scope, MediaType::Movie, path_str)
                .await?
            {
                Some((r, f)) => (Some(r), (!f.is_empty()).then_some(f)),
                None => (None, None),
            }
        } else {
            let root_norm = raw_req_root.as_deref().unwrap_or("").trim_end_matches('/');
            let rel = path_str
                .trim_end_matches('/')
                .strip_prefix(root_norm)
                .and_then(|s| s.strip_prefix('/'))
                .map(|s| s.trim_matches('/').to_string())
                .filter(|s| !s.is_empty());
            (None, rel)
        }
    } else {
        (None, None)
    };
    let effective_root = raw_req_root.or(derived_root);
    let req_root = effective_root.as_deref();
    // Validate scope and explicit/derived root folder BEFORE mutating the catalog.
    let (pre_lib_id, _, _) =
        resolve_scoped_root_folder(&runtime, scope, MediaType::Movie, req_root).await?;

    let mut tmdb_id = body
        .get("tmdbId")
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok())
        .filter(|t| *t > 0);
    let imdb_id = body
        .get("imdbId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let title = body
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ArrError::bad_request("Movie 'title' is required"))?
        .to_string();
    let year = body
        .get("year")
        .and_then(Value::as_i64)
        .filter(|y| *y > 0)
        .and_then(|y| i32::try_from(y).ok());

    if tmdb_id.is_none()
        && let Some(ref imdb) = imdb_id
    {
        if let Ok(Some(local)) = runtime
            .catalog
            .find_by_external_id(ExternalIdProvider::Imdb, imdb)
            .await
        {
            tmdb_id = ext_id_int(&local, ExternalIdProvider::TmdbMovie).filter(|v| *v > 0);
        }
        if tmdb_id.is_none()
            && let Ok(Ok(Some(resolved))) = tokio::time::timeout(
                Duration::from_secs(METADATA_SYNC_TIMEOUT_SECS),
                runtime
                    .catalog
                    .resolve_movie_tmdb_by_imdb(imdb, &runtime.settings),
            )
            .await
        {
            tmdb_id = Some(resolved);
        }
    }

    if matches!(scope, ArrScope::Library(_))
        && let Some(tid) = tmdb_id
        && let Ok(Some(existing_item)) = runtime
            .catalog
            .find_by_external_id(ExternalIdProvider::TmdbMovie, &tid.to_string())
            .await
        && list_targets_with_filter(
            &runtime,
            TargetListFilter {
                library_id: Some(pre_lib_id),
                media_item_id: Some(existing_item.id),
                ..Default::default()
            },
        )
        .await
        .is_ok_and(|rows| !rows.is_empty())
    {
        return Err(ArrError::bad_request(
            "This movie has already been added to this library",
        ));
    }

    let mut external_ids = Vec::new();
    if let Some(tid) = tmdb_id {
        external_ids.push((ExternalIdProvider::TmdbMovie, tid.to_string()));
    }
    if let Some(imdb) = imdb_id {
        external_ids.push((ExternalIdProvider::Imdb, imdb));
    }

    let mut item = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: title.clone(),
            year,
            overview: body
                .get("overview")
                .and_then(Value::as_str)
                .map(str::to_string),
            status: body
                .get("status")
                .and_then(Value::as_str)
                .map(str::to_string),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: body
                .get("runtime")
                .and_then(Value::as_i64)
                .filter(|r| *r > 0)
                .and_then(|r| i32::try_from(r).ok()),
            content_rating: None,
            original_language: None,
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids,
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await?;

    if item.last_metadata_sync_at.is_none()
        && ext_id_int(&item, ExternalIdProvider::TmdbMovie).is_some()
    {
        match tokio::time::timeout(
            Duration::from_secs(METADATA_SYNC_TIMEOUT_SECS),
            runtime.catalog.refresh_media_metadata(
                item.id,
                Some(&runtime.quality),
                &runtime.settings,
            ),
        )
        .await
        {
            Ok(Ok(refreshed)) => item = refreshed,
            Ok(Err(err)) => {
                tracing::warn!(
                    media_item_id = %item.id,
                    error = %err,
                    "arr_v3 add_movie metadata sync failed; continuing with local payload"
                );
            }
            Err(_) => {
                tracing::warn!(
                    media_item_id = %item.id,
                    "arr_v3 add_movie metadata sync timed out; continuing with local payload"
                );
            }
        }
    }

    let folder_name = body
        .get("folder")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(derived_folder)
        .unwrap_or_else(|| {
            marquee_core::sanitize_default_folder_name(&title, year, item.id.as_i64())
        });

    let quality_profile_id = body
        .get("qualityProfileId")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0)
        .map(QualityProfileId::new);
    let monitor_opt = body
        .get("addOptions")
        .and_then(|o| o.get("monitor"))
        .and_then(Value::as_str)
        .map(|s| s.to_ascii_lowercase());
    let monitored = if monitor_opt.as_deref() == Some("none") {
        false
    } else {
        body.get("monitored")
            .and_then(Value::as_bool)
            .unwrap_or(true)
    };
    let minimum_availability = match body
        .get("minimumAvailability")
        .and_then(Value::as_str)
        .unwrap_or("released")
        .to_ascii_lowercase()
        .as_str()
    {
        "announced" => MinimumAvailability::Announced,
        "incinemas" | "in_cinemas" => MinimumAvailability::InCinemas,
        _ => MinimumAvailability::Released,
    };
    let tag_ids: Vec<TagId> = body
        .get("tags")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_i64)
                .map(TagId::new)
                .collect()
        })
        .unwrap_or_default();

    let (lib_id, rf_id, root_path, target_label, routing_mode, routed_by_rule_id) =
        resolve_routed_target_placement(
            &runtime,
            scope,
            MediaType::Movie,
            &item,
            req_root,
            &folder_name,
            quality_profile_id,
            &tag_ids,
        )
        .await?;
    if !list_targets_with_filter(
        &runtime,
        TargetListFilter {
            library_id: Some(lib_id),
            media_item_id: Some(item.id),
            ..Default::default()
        },
    )
    .await?
    .is_empty()
    {
        return Err(ArrError::bad_request(
            "This movie has already been added to this library",
        ));
    }

    let detail = runtime
        .targets
        .create_target_with_routing(
            CreateVersionTargetInput {
                media_item_id: item.id,
                library_id: lib_id,
                root_folder_id: rf_id,
                label: target_label,
                folder_path: folder_name,
                quality_profile_id,
                monitored,
                monitor_preset: MonitorPreset::All,
                monitor_new_items: marquee_domain::MonitorNewItems::All,
                edition: None,
                preferred_language: None,
                minimum_availability,
                use_season_folders: false,
                source_kind: SourceKind::ArrApi,
                tag_ids,
                inherit_library_defaults: quality_profile_id.is_none(),
                inherit_library_default_tags: Some(true),
            },
            routing_mode,
            routed_by_rule_id,
        )
        .await?;

    if monitor_opt.as_deref() == Some("movieandcollection")
        && let Some(cid) = item.collection_id
    {
        let _ = runtime
            .catalog
            .update_collection(
                cid,
                marquee_core::UpdateCollectionInput {
                    monitored: Some(true),
                    ..Default::default()
                },
            )
            .await;
    }

    if search_for_movie && detail.summary.monitored {
        let _ = runtime
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: JOB_TARGET_SEARCH.to_string(),
                queue_class: QueueClass::ExternalApi,
                dedup_key: Some(target_search_dedup_key(detail.summary.id.as_i64())),
                priority: 5,
                payload: json!({
                    "arr_command": "MoviesSearch",
                    "arr_scope": scope.scope_tag(),
                    "library_id": lib_id.as_i64(),
                    "version_target_id": detail.summary.id.as_i64(),
                }),
                max_attempts: 1,
                created_by_user_id: Some(principal.user_id),
            })
            .await;
    }

    let mut rf_map = HashMap::new();
    rf_map.insert(rf_id.as_i64(), root_path);
    let cover_ctx = load_mediacover_ctx(&runtime, scope).await;
    Ok((
        StatusCode::CREATED,
        Json(movie_to_arr_json(&detail, &item, &rf_map, &cover_ctx)),
    ))
}

pub async fn update_movie_by_path(
    state: State<Arc<AppRuntime>>,
    scope: ArrScopeExt,
    ArrRequireLibraryManage(_principal): ArrRequireLibraryManage,
    ArrId(id): ArrId,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    update_movie_inner(state.0, scope.0, id, body).await
}

pub async fn update_movie_from_body(
    state: State<Arc<AppRuntime>>,
    scope: ArrScopeExt,
    ArrRequireLibraryManage(_principal): ArrRequireLibraryManage,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    let id = body
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| ArrError::bad_request("Missing movie 'id'"))?;
    update_movie_inner(state.0, scope.0, id, body).await
}

async fn update_movie_inner(
    runtime: Arc<AppRuntime>,
    scope: ArrScope,
    id: i64,
    body: Value,
) -> Result<Json<Value>, ArrError> {
    let (_existing, _existing_item) =
        load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(id), true, "Movie")
            .await?;

    let qp = body
        .get("qualityProfileId")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
        .map(|v| Some(QualityProfileId::new(v)));
    let monitored = body.get("monitored").and_then(Value::as_bool);
    let min_avail = body
        .get("minimumAvailability")
        .and_then(Value::as_str)
        .map(|s| match s.to_ascii_lowercase().as_str() {
            "announced" => MinimumAvailability::Announced,
            "incinemas" | "in_cinemas" => MinimumAvailability::InCinemas,
            _ => MinimumAvailability::Released,
        });
    let tag_ids = body.get("tags").and_then(Value::as_array).map(|arr| {
        arr.iter()
            .filter_map(Value::as_i64)
            .map(TagId::new)
            .collect()
    });

    let updated = runtime
        .targets
        .update_target(
            VersionTargetId::new(id),
            UpdateVersionTargetInput {
                quality_profile_id: qp,
                monitored,
                minimum_availability: min_avail,
                tag_ids,
                ..Default::default()
            },
        )
        .await?;
    let item = runtime
        .catalog
        .get_item(updated.summary.media_item_id)
        .await?;
    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    let cover_ctx = load_mediacover_ctx(&runtime, scope).await;
    Ok(Json(movie_to_arr_json(&updated, &item, &rf_map, &cover_ctx)))
}

pub async fn delete_movie(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireLibraryDelete(_principal): ArrRequireLibraryDelete,
    ArrId(id): ArrId,
    q: ArrQuery,
) -> Result<StatusCode, ArrError> {
    let _ = load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(id), true, "Movie")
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
    Ok(StatusCode::OK)
}

pub async fn bulk_edit_movies(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireLibraryManage(_principal): ArrRequireLibraryManage,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    let movie_ids: Vec<i64> = body
        .get("movieIds")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_i64)
                .filter(|v| *v > 0)
                .collect()
        })
        .unwrap_or_default();
    if movie_ids.is_empty() {
        return Err(ArrError::bad_request("movieIds must be a non-empty array"));
    }
    if movie_ids.len() > MAX_EDITOR_IDS {
        return Err(ArrError::bad_request(format!(
            "movieIds cannot exceed {MAX_EDITOR_IDS} entries"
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
    let minimum_availability = body
        .get("minimumAvailability")
        .and_then(Value::as_str)
        .map(|s| match s.to_ascii_lowercase().as_str() {
            "announced" => MinimumAvailability::Announced,
            "incinemas" | "in_cinemas" => MinimumAvailability::InCinemas,
            _ => MinimumAvailability::Released,
        });
    let root_folder_target = if let Some(rf_path) = body
        .get("rootFolderPath")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let (lib_id, rf_id, _) =
            resolve_exact_scoped_root_folder(&runtime, scope, MediaType::Movie, rf_path)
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
    // before mutating any of them.
    let mut loaded = Vec::with_capacity(movie_ids.len());
    let mut seen = HashSet::with_capacity(movie_ids.len());
    for id in movie_ids {
        if !seen.insert(id) {
            continue;
        }
        let pair =
            load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(id), true, "Movie")
                .await?;
        if let Some((dest_lib_id, _)) = root_folder_target
            && pair.0.summary.library_id != dest_lib_id
        {
            return Err(ArrError::bad_request(format!(
                "Movie {} belongs to a different library than the requested rootFolderPath",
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
    let cover_ctx = load_mediacover_ctx(&runtime, scope).await;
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
                    minimum_availability,
                    tag_ids: next_tags,
                    ..Default::default()
                },
            )
            .await?;
        out.push(movie_to_arr_json(&updated, &item, &rf_map, &cover_ctx));
    }

    Ok(Json(Value::Array(out)))
}

pub async fn bulk_delete_movies(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireLibraryDelete(_principal): ArrRequireLibraryDelete,
    Json(body): Json<Value>,
) -> Result<StatusCode, ArrError> {
    let movie_ids: Vec<i64> = body
        .get("movieIds")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_i64)
                .filter(|v| *v > 0)
                .collect()
        })
        .unwrap_or_default();
    if movie_ids.is_empty() {
        return Err(ArrError::bad_request("movieIds must be a non-empty array"));
    }
    if movie_ids.len() > MAX_EDITOR_IDS {
        return Err(ArrError::bad_request(format!(
            "movieIds cannot exceed {MAX_EDITOR_IDS} entries"
        )));
    }
    let delete_files = body
        .get("deleteFiles")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let add_excl = body
        .get("addImportExclusion")
        .or_else(|| body.get("addImportListExclusion"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut validated = Vec::with_capacity(movie_ids.len());
    let mut seen = HashSet::with_capacity(movie_ids.len());
    for id in movie_ids {
        if !seen.insert(id) {
            continue;
        }
        let (detail, _) =
            load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(id), true, "Movie")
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
