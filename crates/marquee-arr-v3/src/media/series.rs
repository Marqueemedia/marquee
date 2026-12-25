//! Arr v3 `/series` and `/series/editor` CRUD and bulk-edit handlers.
//!
//! Owns translating Sonarr series list/get/add/update/delete/bulk payloads (including `?tvdbId=`
//! fast-path lookups and `addOptions` search job dispatch) into `marquee-core` service calls.
//! Does *not* own movie endpoints (`media/movies.rs`) or episode monitoring (`media/episodes.rs`).
//! Invariant: enforces `ArrScope` episodic-library isolation, `library.*` + `queue.manage` RBAC, and `MAX_EDITOR_IDS` (200).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use axum::{Json, extract::State, http::StatusCode};
use serde_json::{Value, json};

use marquee_core::jobs::target_search_dedup_key;
use marquee_core::{
    AppRuntime, CreateVersionTargetInput, EnqueueJobRequest, JOB_TARGET_SEARCH, MediaItemDetail,
    TargetListFilter, UpdateVersionTargetInput, UpsertSeriesInput,
};
use marquee_domain::{
    ExternalIdProvider, MediaItemId, MediaType, MinimumAvailability, MonitorNewItems,
    MonitorPreset, QualityProfileId, QueueClass, SeriesType, SourceKind, TagId, VersionTargetId,
};

use super::{
    derive_root_and_folder_from_path, ext_id_int, list_scoped_targets,
    list_targets_with_filter, load_scoped_target_and_item, resolve_exact_scoped_root_folder,
    resolve_routed_target_placement, root_folder_path_map, series_to_arr_json,
};
use crate::{ArrError, ArrId, ArrPrincipal, ArrScope, ArrScopeExt};

const MAX_EDITOR_IDS: usize = 200;
const METADATA_SYNC_TIMEOUT_SECS: u64 = 10;

pub async fn list_series(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: crate::ArrQuery,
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

    // Fast path when ?tvdbId= is supplied: indexed lookup instead of scanning all targets.
    if let Some(tvdb) = q.get_i32("tvdbId") {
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
        let summaries = list_targets_with_filter(
            &runtime,
            TargetListFilter {
                library_id: scope.library_id(),
                media_item_id: Some(item.id),
                ..Default::default()
            },
        )
        .await?;
        let mut out = Vec::new();
        for s in summaries {
            if !episodic_lib_ids.contains(&s.library_id.as_i64()) {
                continue;
            }
            let detail = runtime.targets.get_target(s.id).await?;
            out.push(series_to_arr_json(&detail, &item, &rf_map));
        }
        return Ok(Json(Value::Array(out)));
    }

    let summaries = list_scoped_targets(&runtime, scope).await?;
    let mut item_cache: HashMap<MediaItemId, MediaItemDetail> = HashMap::new();
    let mut out = Vec::new();
    for s in summaries {
        if !episodic_lib_ids.contains(&s.library_id.as_i64()) {
            continue;
        }
        let item = if let Some(cached) = item_cache.get(&s.media_item_id) {
            cached
        } else {
            let loaded = runtime.catalog.get_item(s.media_item_id).await?;
            item_cache.entry(s.media_item_id).or_insert(loaded)
        };
        if !matches!(item.media_type, MediaType::Series | MediaType::Anime) {
            continue;
        }
        let detail = runtime.targets.get_target(s.id).await?;
        out.push(series_to_arr_json(&detail, item, &rf_map));
    }
    Ok(Json(Value::Array(out)))
}

pub async fn get_series(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let (detail, item) =
        load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(id), false, "Series")
            .await?;
    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    Ok(Json(series_to_arr_json(&detail, &item, &rf_map)))
}

pub async fn add_series(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    principal.require_permission("library.manage")?;
    let search_for_missing = body
        .get("addOptions")
        .and_then(|o| o.get("searchForMissingEpisodes"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let search_for_cutoff = body
        .get("addOptions")
        .and_then(|o| o.get("searchForCutoffUnmetEpisodes"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if search_for_missing || search_for_cutoff {
        principal.require_permission("queue.manage")?;
    }
    if !scope.allows_media_type(MediaType::Series) {
        return Err(ArrError::bad_request(
            "This Arr endpoint is not a Sonarr/series scope",
        ));
    }

    let title = body
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ArrError::bad_request("Series 'title' is required"))?
        .to_string();
    let year = body
        .get("year")
        .and_then(Value::as_i64)
        .filter(|y| *y > 0)
        .and_then(|y| i32::try_from(y).ok());

    let series_type = match body
        .get("seriesType")
        .and_then(Value::as_str)
        .unwrap_or("standard")
        .to_ascii_lowercase()
        .as_str()
    {
        "anime" => SeriesType::Anime,
        "daily" => SeriesType::Daily,
        _ => SeriesType::Standard,
    };
    let requested_media_type = if series_type == SeriesType::Anime {
        MediaType::Anime
    } else {
        MediaType::Series
    };
    let req_root_pre = body.get("rootFolderPath").and_then(Value::as_str);
    let (pre_lib_id, _, _) =
        super::resolve_scoped_root_folder(&runtime, scope, requested_media_type, req_root_pre)
            .await?;
    let media_type = runtime
        .libraries
        .list()
        .await?
        .into_iter()
        .find(|l| l.id == pre_lib_id)
        .map(|l| l.media_type)
        .unwrap_or(requested_media_type);

    let tvdb_id = body
        .get("tvdbId")
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok())
        .filter(|v| *v > 0);
    let mut tmdb_id = body
        .get("tmdbId")
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok())
        .filter(|v| *v > 0);
    let imdb_id = body
        .get("imdbId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if tmdb_id.is_none()
        && let Some(tvdb) = tvdb_id
    {
        if let Ok(Some(local)) = runtime
            .catalog
            .find_by_external_id(ExternalIdProvider::Tvdb, &tvdb.to_string())
            .await
        {
            tmdb_id = ext_id_int(&local, ExternalIdProvider::TmdbTv).filter(|v| *v > 0);
        }
        if tmdb_id.is_none()
            && let Ok(Ok(Some(resolved))) = tokio::time::timeout(
                Duration::from_secs(METADATA_SYNC_TIMEOUT_SECS),
                runtime
                    .catalog
                    .resolve_tv_tmdb_by_tvdb(tvdb, &runtime.settings),
            )
            .await
        {
            tmdb_id = Some(resolved);
        }
    }

    let mut external_ids = Vec::new();
    if let Some(tvdb) = tvdb_id {
        external_ids.push((ExternalIdProvider::Tvdb, tvdb.to_string()));
    }
    if let Some(tmdb) = tmdb_id {
        external_ids.push((ExternalIdProvider::TmdbTv, tmdb.to_string()));
    }
    if let Some(imdb) = imdb_id {
        external_ids.push((ExternalIdProvider::Imdb, imdb));
    }

    let mut item = runtime
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type,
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
            series_type,
            broadcast_type: None,
            network_name: body
                .get("network")
                .and_then(Value::as_str)
                .map(str::to_string),
            episode_ordering: runtime.settings.default_episode_ordering().await,
            tmdb_episode_group_id: None,
            external_ids,
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await?;

    // Sync TVDB/TMDB seasons & episodes BEFORE creating the target and applying `body.seasons`
    // monitoring so `set_season_monitoring` sees real episodes and 201 Created returns populated seasons.
    if item.last_metadata_sync_at.is_none()
        && (ext_id_int(&item, ExternalIdProvider::Tvdb).is_some()
            || ext_id_int(&item, ExternalIdProvider::TmdbTv).is_some())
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
                    "arr_v3 add_series metadata sync failed; continuing with local payload"
                );
            }
            Err(_) => {
                tracing::warn!(
                    media_item_id = %item.id,
                    "arr_v3 add_series metadata sync timed out; continuing with local payload"
                );
            }
        }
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
            match derive_root_and_folder_from_path(&runtime, scope, media_type, path_str).await? {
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

    let folder_name = body
        .get("folder")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(derived_folder)
        .unwrap_or_else(|| title.clone());

    let quality_profile_id = body
        .get("qualityProfileId")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0)
        .map(QualityProfileId::new);
    let monitored = body
        .get("monitored")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let use_season_folders = body
        .get("seasonFolder")
        .and_then(Value::as_bool)
        .unwrap_or(true);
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

    let monitor_preset = match body
        .get("addOptions")
        .and_then(|o| o.get("monitor"))
        .and_then(Value::as_str)
        .unwrap_or("all")
        .to_ascii_lowercase()
        .as_str()
    {
        "future" => MonitorPreset::Future,
        "missing" => MonitorPreset::Missing,
        "existing" => MonitorPreset::Existing,
        "firstseason" | "first_season" => MonitorPreset::FirstSeason,
        "latestseason" | "latest_season" => MonitorPreset::LatestSeason,
        "pilot" => MonitorPreset::Pilot,
        "none" => MonitorPreset::None,
        _ => MonitorPreset::All,
    };

    let (lib_id, rf_id, root_path, target_label, routing_mode, routed_by_rule_id) =
        resolve_routed_target_placement(
            &runtime,
            scope,
            media_type,
            &item,
            req_root,
            &folder_name,
            quality_profile_id,
            &tag_ids,
        )
        .await?;

    let monitor_new_items = match body
        .get("monitorNewItems")
        .and_then(Value::as_str)
        .unwrap_or("all")
        .to_ascii_lowercase()
        .as_str()
    {
        "none" => MonitorNewItems::None,
        _ => MonitorNewItems::All,
    };

    let mut detail = runtime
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
                monitor_preset,
                monitor_new_items,
                edition: None,
                preferred_language: None,
                minimum_availability: MinimumAvailability::Released,
                use_season_folders,
                source_kind: SourceKind::ArrApi,
                tag_ids,
                inherit_library_defaults: quality_profile_id.is_none(),
            },
            routing_mode,
            routed_by_rule_id,
        )
        .await?;

    if let Some(seasons_arr) = body.get("seasons").and_then(Value::as_array) {
        for s_val in seasons_arr {
            if let (Some(sn), Some(s_mon)) = (
                s_val
                    .get("seasonNumber")
                    .and_then(Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok()),
                s_val.get("monitored").and_then(Value::as_bool),
            ) && let Ok(updated) = runtime
                .targets
                .set_season_monitoring(detail.summary.id, sn, s_mon)
                .await
            {
                detail = updated;
            }
        }
    }

    if search_for_missing || search_for_cutoff {
        let _ = runtime
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: JOB_TARGET_SEARCH.to_string(),
                queue_class: QueueClass::ExternalApi,
                dedup_key: Some(target_search_dedup_key(detail.summary.id.as_i64())),
                priority: 5,
                payload: json!({
                    "arr_command": "SeriesSearch",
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
    Ok((
        StatusCode::CREATED,
        Json(series_to_arr_json(&detail, &item, &rf_map)),
    ))
}

pub async fn update_series_by_path(
    state: State<Arc<AppRuntime>>,
    scope: ArrScopeExt,
    principal: ArrPrincipal,
    ArrId(id): ArrId,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    update_series_inner(state.0, scope.0, principal.0, id, body).await
}

pub async fn update_series_from_body(
    state: State<Arc<AppRuntime>>,
    scope: ArrScopeExt,
    principal: ArrPrincipal,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    let id = body
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| ArrError::bad_request("Missing series 'id'"))?;
    update_series_inner(state.0, scope.0, principal.0, id, body).await
}

async fn update_series_inner(
    runtime: Arc<AppRuntime>,
    scope: ArrScope,
    principal: marquee_core::AuthPrincipal,
    id: i64,
    body: Value,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.manage")?;
    let (_existing, _existing_item) =
        load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(id), false, "Series")
            .await?;

    let qp = body
        .get("qualityProfileId")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
        .map(|v| Some(QualityProfileId::new(v)));
    let monitored = body.get("monitored").and_then(Value::as_bool);
    let monitor_new_items = body
        .get("monitorNewItems")
        .and_then(Value::as_str)
        .map(|raw| match raw.to_ascii_lowercase().as_str() {
            "none" => MonitorNewItems::None,
            _ => MonitorNewItems::All,
        });
    let use_season_folders = body.get("seasonFolder").and_then(Value::as_bool);
    let tag_ids = body.get("tags").and_then(Value::as_array).map(|arr| {
        arr.iter()
            .filter_map(Value::as_i64)
            .map(TagId::new)
            .collect()
    });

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
                ..Default::default()
            },
        )
        .await?;

    // Honor per-season monitoring updates sent by Sonarr/Seerr/Maintainerr clients on PUT /series.
    if let Some(seasons_arr) = body.get("seasons").and_then(Value::as_array) {
        for s_val in seasons_arr {
            if let (Some(sn), Some(s_mon)) = (
                s_val
                    .get("seasonNumber")
                    .and_then(Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok()),
                s_val.get("monitored").and_then(Value::as_bool),
            ) {
                let any_differs = updated
                    .episodes
                    .iter()
                    .any(|e| e.season_number == sn && e.monitored != s_mon);
                if any_differs
                    && let Ok(next) = runtime
                        .targets
                        .set_season_monitoring(updated.summary.id, sn, s_mon)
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
    Ok(Json(series_to_arr_json(&updated, &item, &rf_map)))
}

pub async fn delete_series(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
    q: crate::ArrQuery,
) -> Result<StatusCode, ArrError> {
    principal.require_permission("library.delete")?;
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
    Ok(StatusCode::OK)
}

pub async fn bulk_edit_series(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.manage")?;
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

    let mut loaded = Vec::with_capacity(series_ids.len());
    let mut seen = HashSet::with_capacity(series_ids.len());
    for id in series_ids {
        if !seen.insert(id) {
            continue;
        }
        let pair =
            load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(id), false, "Series")
                .await?;
        loaded.push(pair);
    }

    let monitored = body.get("monitored").and_then(Value::as_bool);
    let quality_profile_id = body
        .get("qualityProfileId")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
        .map(|v| Some(QualityProfileId::new(v)));
    let use_season_folders = body.get("seasonFolder").and_then(Value::as_bool);
    let root_folder_id = if let Some(rf_path) = body
        .get("rootFolderPath")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let (_, rf_id, _) =
            resolve_exact_scoped_root_folder(&runtime, scope, MediaType::Series, rf_path)
                .await?
                .ok_or_else(|| {
                    ArrError::bad_request(format!(
                        "Root folder '{rf_path}' does not exist in this Arr scope"
                    ))
                })?;
        Some(rf_id)
    } else {
        None
    };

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
        .unwrap_or("replace")
        .to_ascii_lowercase();

    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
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
                    root_folder_id,
                    quality_profile_id,
                    monitored,
                    use_season_folders,
                    tag_ids: next_tags,
                    ..Default::default()
                },
            )
            .await?;
        out.push(series_to_arr_json(&updated, &item, &rf_map));
    }

    Ok(Json(Value::Array(out)))
}

pub async fn bulk_delete_series(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Json(body): Json<Value>,
) -> Result<StatusCode, ArrError> {
    principal.require_permission("library.delete")?;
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
