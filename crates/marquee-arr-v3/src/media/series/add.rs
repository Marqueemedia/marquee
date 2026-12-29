//! Arr v3 `POST /series` creation handler.
//!
//! Owns validating scope and root folder before catalog upsert, resolving TVDB→TMDB IDs,
//! triggering bounded initial metadata sync, preserving `seasons[]` monitoring overrides, and
//! optionally enqueueing `JOB_TARGET_SEARCH`. Does *not* own listing/updating (`crud.rs`) or bulk
//! edits (`editor.rs`).
//! Invariant: requires pre-body `ArrRequireLibraryManage` (plus `queue.manage` for search options).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::{Json, extract::State, http::StatusCode};
use serde_json::{Value, json};

use marquee_core::jobs::target_search_dedup_key;
use marquee_core::{
    AppRuntime, CreateVersionTargetInput, EnqueueJobRequest, JOB_METADATA_REFRESH,
    JOB_TARGET_SEARCH, TargetListFilter, UpsertSeriesInput,
};
use marquee_domain::{
    ExternalIdProvider, MediaType, MinimumAvailability, MonitorNewItems, MonitorPreset,
    QueueClass, SeriesType, SourceKind,
};

use super::METADATA_SYNC_TIMEOUT_SECS;
use super::super::{
    ext_id_int, list_targets_with_filter, load_mediacover_ctx, resolve_routed_target_placement,
    resolve_scoped_root_folder, series_to_arr_json, validate_arr_path_and_folder,
    validate_arr_quality_profile, validate_arr_tags_exist,
};
use crate::{ArrAuditContext, ArrError, ArrRequireLibraryManage, ArrScopeExt};

pub async fn add_series(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireLibraryManage(principal): ArrRequireLibraryManage,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    if !body.is_object() {
        return Err(ArrError::bad_request("Request body must be a JSON object"));
    }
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

    let series_type = match body.get("seriesType") {
        None | Some(Value::Null) => SeriesType::Standard,
        Some(v) => {
            let raw = v
                .as_str()
                .ok_or_else(|| ArrError::bad_request("'seriesType' must be a string"))?;
            match raw.trim().to_ascii_lowercase().as_str() {
                "standard" => SeriesType::Standard,
                "anime" => SeriesType::Anime,
                "daily" => SeriesType::Daily,
                _ => {
                    return Err(ArrError::bad_request(format!(
                        "Invalid seriesType '{raw}'; expected 'standard', 'daily', or 'anime'"
                    )));
                }
            }
        }
    };
    let monitor_new_items = match body.get("monitorNewItems") {
        None | Some(Value::Null) => MonitorNewItems::All,
        Some(v) => {
            let raw = v
                .as_str()
                .ok_or_else(|| ArrError::bad_request("'monitorNewItems' must be a string"))?;
            match raw.trim().to_ascii_lowercase().as_str() {
                "all" => MonitorNewItems::All,
                "none" => MonitorNewItems::None,
                _ => {
                    return Err(ArrError::bad_request(format!(
                        "Invalid monitorNewItems '{raw}'; expected 'all' or 'none'"
                    )));
                }
            }
        }
    };
    let requested_media_type = if series_type == SeriesType::Anime {
        MediaType::Anime
    } else {
        MediaType::Series
    };
    let raw_req_root = body
        .get("rootFolderPath")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let raw_path = body
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let explicit_folder = body
        .get("folder")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let (effective_root, validated_folder) = validate_arr_path_and_folder(
        &runtime,
        scope,
        requested_media_type,
        raw_req_root,
        raw_path,
        explicit_folder,
    )
    .await?;
    let req_root = effective_root.as_deref();
    let (pre_lib_id, _, _) =
        resolve_scoped_root_folder(&runtime, scope, requested_media_type, req_root).await?;
    let quality_profile_id =
        validate_arr_quality_profile(&runtime, body.get("qualityProfileId"), false).await?;
    let tag_ids = validate_arr_tags_exist(&runtime, body.get("tags"))
        .await?
        .unwrap_or_default();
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

    let mut existing_local = None;
    if let Some(tvdb) = tvdb_id {
        existing_local = runtime
            .catalog
            .find_by_external_id(ExternalIdProvider::Tvdb, &tvdb.to_string())
            .await?;
    }
    if existing_local.is_none()
        && let Some(tmdb) = tmdb_id
    {
        existing_local = runtime
            .catalog
            .find_by_external_id(ExternalIdProvider::TmdbTv, &tmdb.to_string())
            .await?;
    }
    if existing_local.is_none()
        && let Some(ref imdb) = imdb_id
    {
        existing_local = runtime
            .catalog
            .find_by_external_id(ExternalIdProvider::Imdb, imdb)
            .await?
            .filter(|item| matches!(item.media_type, MediaType::Series | MediaType::Anime));
    }

    if tmdb_id.is_none()
        && let Some(tvdb) = tvdb_id
    {
        if let Some(ref local) = existing_local {
            tmdb_id = ext_id_int(local, ExternalIdProvider::TmdbTv).filter(|v| *v > 0);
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
            if existing_local.is_none() {
                existing_local = runtime
                    .catalog
                    .find_by_external_id(ExternalIdProvider::TmdbTv, &resolved.to_string())
                    .await?;
            }
        }
    }

    // Check duplicate target across ALL scopes BEFORE mutating `media_items`.
    if let Some(ref existing_item) = existing_local
        && !list_targets_with_filter(
            &runtime,
            TargetListFilter {
                library_id: Some(pre_lib_id),
                media_item_id: Some(existing_item.id),
                ..Default::default()
            },
        )
        .await?
        .is_empty()
    {
        return Err(ArrError::bad_request(
            "This series has already been added to this library",
        ));
    }

    let mut item = match existing_local {
        Some(local) => local,
        None => {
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
            runtime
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
                .await?
        }
    };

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

    let folder_name = validated_folder.unwrap_or_else(|| {
        marquee_core::sanitize_default_folder_name(&title, year, item.id.as_i64())
    });

    let monitored = body
        .get("monitored")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let use_season_folders = body
        .get("seasonFolder")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let explicit_monitor_preset = body
        .get("addOptions")
        .and_then(|o| o.get("monitor"))
        .and_then(Value::as_str)
        .map(|s| s.to_ascii_lowercase());
    let has_explicit_seasons = body
        .get("seasons")
        .and_then(Value::as_array)
        .is_some_and(|arr| !arr.is_empty());

    // H-9: When callers specify explicit `seasons[]` overrides without `addOptions.monitor`,
    // keep the preset as `All` (or `None` when the parent is unmonitored) and then apply each
    // season flag without clobbering `monitored: false`.
    let monitor_preset = match explicit_monitor_preset.as_deref() {
        Some("future") => MonitorPreset::Future,
        Some("missing") => MonitorPreset::Missing,
        Some("existing") => MonitorPreset::Existing,
        Some("firstseason" | "first_season") => MonitorPreset::FirstSeason,
        Some("latestseason" | "latest_season") => MonitorPreset::LatestSeason,
        Some("pilot") => MonitorPreset::Pilot,
        Some("none") => MonitorPreset::None,
        Some(_) => MonitorPreset::All,
        None if has_explicit_seasons && !monitored => MonitorPreset::None,
        None => MonitorPreset::All,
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
            "This series has already been added to this library",
        ));
    }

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
                inherit_library_default_tags: Some(true),
            },
            routing_mode,
            routed_by_rule_id,
        )
        .await?;

    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "media.target_created",
            None,
            audit_ctx,
            Some(json!({
                "target_id": detail.summary.id.as_i64(),
                "media_item_id": item.id.as_i64(),
                "library_id": lib_id.as_i64(),
                "media_type": media_type.as_str(),
                "via": "arr_v3",
            })),
        )
        .await;

    let mut deferred_season_overrides: Vec<[Value; 2]> = Vec::new();
    if let Some(seasons_arr) = body.get("seasons").and_then(Value::as_array) {
        let allow_enable_target = monitored;
        let mode = explicit_monitor_preset.as_deref();
        if mode != Some("none") {
            let selective_preset = matches!(
                mode,
                Some(
                    "future"
                        | "missing"
                        | "existing"
                        | "firstseason"
                        | "first_season"
                        | "latestseason"
                        | "latest_season"
                        | "pilot"
                )
            );
            for s_val in seasons_arr {
                if let (Some(sn), Some(s_mon)) = (
                    s_val
                        .get("seasonNumber")
                        .and_then(Value::as_i64)
                        .and_then(|v| i32::try_from(v).ok()),
                    s_val.get("monitored").and_then(Value::as_bool),
                ) {
                    // Preserve selective `addOptions.monitor` presets by only applying explicit
                    // `monitored: false` exclusions from `/series/lookup` `seasons[]` payloads.
                    if selective_preset && s_mon {
                        continue;
                    }
                    if item.seasons.is_empty() {
                        deferred_season_overrides.push([json!(sn), json!(s_mon)]);
                        continue;
                    }
                    if let Ok(updated) = runtime
                        .targets
                        .set_season_monitoring_with_parent_flag(
                            detail.summary.id,
                            sn,
                            s_mon,
                            allow_enable_target,
                        )
                        .await
                    {
                        detail = updated;
                    }
                }
            }
        }
    }
    if !deferred_season_overrides.is_empty() {
        let _ = runtime
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: JOB_METADATA_REFRESH.to_string(),
                queue_class: QueueClass::ExternalApi,
                dedup_key: Some(format!("metadata_refresh:item:{}:seasons", item.id.as_i64())),
                priority: 8,
                payload: json!({
                    "post_refresh_season_overrides": {
                        "media_item_id": item.id.as_i64(),
                        "version_target_id": detail.summary.id.as_i64(),
                        "allow_enable_target": monitored,
                        "overrides": deferred_season_overrides,
                    }
                }),
                max_attempts: 2,
                created_by_user_id: Some(principal.user_id),
            })
            .await;
    }

    let should_search = detail.summary.monitored
        && (search_for_missing
            || (search_for_cutoff && detail.summary.file_count > 0 && !detail.summary.cutoff_met));
    if should_search {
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
    let cover_ctx = load_mediacover_ctx(&runtime, scope).await;
    Ok((
        StatusCode::CREATED,
        Json(series_to_arr_json(&detail, &item, &rf_map, &cover_ctx)),
    ))
}
