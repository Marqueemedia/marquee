//! Arr v3 `/episode` listing, detail, update, and `/episode/monitor` handlers.
//!
//! Owns translating Sonarr episode queries and monitoring updates into `marquee-core` target and
//! catalog views, plus `format_single_episode_arr` for sibling modules. Does *not* own episode
//! metadata sync or file records (`media/files.rs`, `marquee-core::targets`).
//! Invariant: enforces `library.view`/`library.manage`, `ArrScope` checks, and `MAX_EPISODE_IDS` (500) cap.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::{Json, extract::State};
use serde_json::{Value, json};

use marquee_core::{AppRuntime, MediaFileView, MediaItemDetail, VersionTargetDetail};
use marquee_domain::quality::CompiledRuleset;
use marquee_domain::{EpisodeId, MediaFileId, MediaType, VersionTargetId};

use super::{
    MediaCoverCtx, episode_file_to_arr_json, find_scoped_episode_target, format_arr_utc_datetime,
    join_abs_path, load_mediacover_ctx, load_scoped_target_and_item, root_folder_path_map,
    series_to_arr_json,
};
use crate::{
    ArrAuditContext, ArrError, ArrId, ArrPrincipal, ArrQuery, ArrRequireLibraryManage,
    ArrRequireLibraryView, ArrScopeExt, parse_optional_strict_positive_i64,
    parse_strict_positive_i64_array, resolve_scope_media_types,
};

const MAX_EPISODE_IDS: usize = 500;

#[allow(clippy::too_many_arguments)]
pub(crate) fn format_target_episodes_arr(
    target: &VersionTargetDetail,
    item: &MediaItemDetail,
    season_filter: Option<i32>,
    ep_id_filter: Option<&HashSet<i64>>,
    episode_file_id_filter: Option<i64>,
    include_episode_file: bool,
    rf_map: Option<&HashMap<i64, String>>,
    series_json: Option<&Value>,
    grabbed_eps: Option<&HashSet<(i64, i64)>>,
    ruleset: Option<&CompiledRuleset>,
) -> Vec<Value> {
    let mut ep_meta: HashMap<i64, &marquee_core::EpisodeView> = HashMap::new();
    for season in &item.seasons {
        for ep in &season.episodes {
            ep_meta.insert(ep.id.as_i64(), ep);
        }
    }
    let mut ep_to_file: HashMap<i64, &MediaFileView> = HashMap::new();
    for f in &target.files {
        for eid in &f.episode_ids {
            ep_to_file.insert(eid.as_i64(), f);
        }
    }
    let folder_abs = if include_episode_file {
        let root = rf_map
            .and_then(|m| m.get(&target.summary.root_folder_id.as_i64()))
            .map(String::as_str)
            .unwrap_or_default();
        join_abs_path(root, &target.summary.folder_path)
    } else {
        String::new()
    };

    let mut out = Vec::new();
    for tep in &target.episodes {
        if let Some(sn) = season_filter
            && tep.season_number != sn
        {
            continue;
        }
        if let Some(allow) = ep_id_filter
            && !allow.contains(&tep.episode_id.as_i64())
        {
            continue;
        }
        let file = ep_to_file.get(&tep.episode_id.as_i64()).copied();
        let file_id = file.map(|f| f.id.as_i64()).unwrap_or(0);
        if let Some(want_ef_id) = episode_file_id_filter
            && file_id != want_ef_id
        {
            continue;
        }
        let meta = ep_meta.get(&tep.episode_id.as_i64()).copied();
        let air_date_str = meta.and_then(|m| m.air_date.clone());
        let air_date_utc = meta
            .and_then(|m| m.air_timestamp.map(|ts| json!(ts)))
            .or_else(|| format_arr_utc_datetime(air_date_str.as_deref()).map(|s| json!(s)));
        let grabbed = grabbed_eps
            .is_some_and(|g| g.contains(&(target.summary.id.as_i64(), tep.episode_id.as_i64())));
        let mut obj = json!({
            "id": tep.episode_id.as_i64(),
            "seriesId": target.summary.id.as_i64(),
            "tvdbId": meta.and_then(|m| m.tvdb_id).unwrap_or(0),
            "episodeFileId": file_id,
            "seasonNumber": tep.season_number,
            "episodeNumber": tep.episode_number,
            "title": meta.and_then(|m| m.title.clone()).unwrap_or_default(),
            "overview": meta.and_then(|m| m.overview.clone()).unwrap_or_default(),
            "runtime": meta.and_then(|m| m.runtime_mins).or(item.runtime_mins).unwrap_or(0),
            "grabbed": grabbed,
            "unverifiedSceneNumbering": false,
            "hasFile": tep.has_file,
            "monitored": tep.monitored,
        });
        if let Some(map) = obj.as_object_mut() {
            if let Some(abs_num) = meta.and_then(|m| m.absolute_number) {
                map.insert("absoluteEpisodeNumber".to_string(), json!(abs_num));
            }
            if let Some(sn) = meta.and_then(|m| m.scene_season_number) {
                map.insert("sceneSeasonNumber".to_string(), json!(sn));
            }
            if let Some(en) = meta.and_then(|m| m.scene_episode_number) {
                map.insert("sceneEpisodeNumber".to_string(), json!(en));
            }
            if let Some(an) = meta.and_then(|m| m.scene_absolute_number) {
                map.insert("sceneAbsoluteEpisodeNumber".to_string(), json!(an));
            }
            if let Some(ad) = air_date_str {
                map.insert("airDate".to_string(), json!(ad));
            }
            if let Some(utc) = air_date_utc {
                map.insert("airDateUtc".to_string(), utc);
            }
            if include_episode_file && let Some(f) = file {
                map.insert(
                    "episodeFile".to_string(),
                    episode_file_to_arr_json(
                        f,
                        target.summary.id.as_i64(),
                        tep.season_number,
                        &folder_abs,
                        tep.cutoff_met,
                        item.original_language.as_deref(),
                        ruleset,
                    ),
                );
            }
            if let Some(sj) = series_json {
                map.insert("series".to_string(), sj.clone());
            }
        }
        out.push(obj);
    }
    out
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn format_single_episode_arr(
    target: &VersionTargetDetail,
    item: &MediaItemDetail,
    episode_id: i64,
    include_episode_file: bool,
    rf_map: Option<&HashMap<i64, String>>,
    grabbed_eps: Option<&HashSet<(i64, i64)>>,
    ruleset: Option<&CompiledRuleset>,
) -> Option<Value> {
    let filter = HashSet::from([episode_id]);
    format_target_episodes_arr(
        target,
        item,
        None,
        Some(&filter),
        None,
        include_episode_file,
        rf_map,
        None,
        grabbed_eps,
        ruleset,
    )
    .into_iter()
    .next()
}

pub async fn list_episodes(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let series_id = q.get_i64("seriesId");
    let season_number = q.get_i32("seasonNumber");
    let ep_filter = q.get_i64_set("episodeIds");
    let episode_file_id = q.get_i64("episodeFileId").filter(|v| *v > 0);
    let include_episode_file = q.get_bool("includeEpisodeFile").unwrap_or(false);
    let include_series = q.get_bool("includeSeries").unwrap_or(false);

    if let Some(ref allow) = ep_filter
        && allow.len() > MAX_EPISODE_IDS
    {
        return Err(ArrError::bad_request(format!(
            "episodeIds cannot exceed {MAX_EPISODE_IDS} entries"
        )));
    }

    let rf_map = if include_episode_file || include_series {
        let libs = runtime.libraries.list().await?;
        Some(root_folder_path_map(&libs))
    } else {
        None
    };
    let cover_ctx: Option<MediaCoverCtx> = if include_series {
        Some(load_mediacover_ctx(&runtime, scope).await)
    } else {
        None
    };
    let ruleset = if let Some(ref ctx) = cover_ctx {
        ctx.ruleset.clone()
    } else if include_episode_file {
        runtime.quality.compiled_ruleset().await.ok()
    } else {
        None
    };

    if let Some(sid) = series_id {
        let (target, item) =
            load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(sid), false, "Series")
                .await?;
        let grabbed_eps = runtime
            .acquisition
            .active_grabbed_episodes_for_targets(&[target.summary.id])
            .await
            .ok();
        let sj = cover_ctx
            .as_ref()
            .zip(rf_map.as_ref())
            .map(|(ctx, rfm)| series_to_arr_json(&target, &item, rfm, ctx));
        let out = format_target_episodes_arr(
            &target,
            &item,
            season_number,
            ep_filter.as_ref(),
            episode_file_id,
            include_episode_file,
            rf_map.as_ref(),
            sj.as_ref(),
            grabbed_eps.as_ref(),
            ruleset.as_deref(),
        );
        return Ok(Json(Value::Array(out)));
    }

    // Support Bazarr/Sonarr `GET /episode?episodeFileId=123` without explicit `seriesId`.
    if let Some(ef_id) = episode_file_id {
        if !scope.allows_media_type(MediaType::Series) {
            return Ok(Json(Value::Array(Vec::new())));
        }
        let file = match runtime
            .targets
            .get_media_file(MediaFileId::new(ef_id))
            .await
        {
            Ok(f) => f,
            Err(marquee_core::CoreError::NotFound(_)) => {
                return Ok(Json(Value::Array(Vec::new())));
            }
            Err(err) => return Err(err.into()),
        };
        let (target, item) = match load_scoped_target_and_item(
            &runtime,
            scope,
            file.version_target_id,
            false,
            "Series",
        )
        .await
        {
            Ok(pair) => pair,
            Err(e) if e.status == axum::http::StatusCode::NOT_FOUND => {
                return Ok(Json(Value::Array(Vec::new())));
            }
            Err(e) => return Err(e),
        };
        let grabbed_eps = runtime
            .acquisition
            .active_grabbed_episodes_for_targets(&[target.summary.id])
            .await
            .ok();
        let sj = cover_ctx
            .as_ref()
            .zip(rf_map.as_ref())
            .map(|(ctx, rfm)| series_to_arr_json(&target, &item, rfm, ctx));
        let out = format_target_episodes_arr(
            &target,
            &item,
            season_number,
            ep_filter.as_ref(),
            Some(ef_id),
            include_episode_file,
            rf_map.as_ref(),
            sj.as_ref(),
            grabbed_eps.as_ref(),
            ruleset.as_deref(),
        );
        return Ok(Json(Value::Array(out)));
    }

    // Support Sonarr's `GET /episode?episodeIds=1&episodeIds=2` without explicit `seriesId`.
    let Some(ref allow) = ep_filter else {
        return Ok(Json(Value::Array(Vec::new())));
    };
    if !scope.allows_media_type(MediaType::Series) {
        return Ok(Json(Value::Array(Vec::new())));
    }
    let req_ep_ids: Vec<EpisodeId> = allow.iter().copied().map(EpisodeId::new).collect();
    let matches = runtime
        .targets
        .find_targets_for_episode_ids(&req_ep_ids, scope.library_id())
        .await?;
    let mut target_ids: Vec<VersionTargetId> = Vec::new();
    let mut seen_tids: HashSet<VersionTargetId> = HashSet::new();
    for (_, tid, lib_id, media_type) in matches {
        if matches!(media_type, MediaType::Series | MediaType::Anime)
            && scope.allows_library(lib_id, media_type)
            && seen_tids.insert(tid)
        {
            target_ids.push(tid);
        }
    }
    if target_ids.is_empty() {
        return Ok(Json(Value::Array(Vec::new())));
    }
    let grabbed_eps = runtime
        .acquisition
        .active_grabbed_episodes_for_targets(&target_ids)
        .await
        .ok();
    let pairs = runtime
        .targets
        .load_arr_targets_batch(&target_ids, true)
        .await?;
    let mut out = Vec::new();
    for (detail, item) in pairs {
        let sj = cover_ctx
            .as_ref()
            .zip(rf_map.as_ref())
            .map(|(ctx, rfm)| series_to_arr_json(&detail, &item, rfm, ctx));
        out.extend(format_target_episodes_arr(
            &detail,
            &item,
            season_number,
            Some(allow),
            None,
            include_episode_file,
            rf_map.as_ref(),
            sj.as_ref(),
            grabbed_eps.as_ref(),
            ruleset.as_deref(),
        ));
    }
    Ok(Json(Value::Array(out)))
}

pub async fn get_episode(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireLibraryView(_principal): ArrRequireLibraryView,
    ArrId(id): ArrId,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    let include_episode_file = q.get_bool("includeEpisodeFile").unwrap_or(false);
    let include_series = q.get_bool("includeSeries").unwrap_or(false);
    let (target, item) = if let Some(sid) = q.get_i64("seriesId").filter(|v| *v > 0) {
        load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(sid), false, "Series")
            .await?
    } else {
        let (t, it, _, _) = find_scoped_episode_target(&runtime, scope, EpisodeId::new(id))
            .await?
            .ok_or_else(|| ArrError::not_found(format!("Episode {id} not found")))?;
        (t, it)
    };
    let rf_map = if include_episode_file || include_series {
        let libs = runtime.libraries.list().await?;
        Some(root_folder_path_map(&libs))
    } else {
        None
    };
    let cover_ctx = if include_series {
        Some(load_mediacover_ctx(&runtime, scope).await)
    } else {
        None
    };
    let ruleset = if let Some(ref ctx) = cover_ctx {
        ctx.ruleset.clone()
    } else if include_episode_file {
        runtime.quality.compiled_ruleset().await.ok()
    } else {
        None
    };
    let sj = cover_ctx
        .as_ref()
        .zip(rf_map.as_ref())
        .map(|(ctx, rfm)| series_to_arr_json(&target, &item, rfm, ctx));
    let grabbed_eps = runtime
        .acquisition
        .active_grabbed_episodes_for_targets(&[target.summary.id])
        .await
        .ok();
    let filter = HashSet::from([id]);
    let ep = format_target_episodes_arr(
        &target,
        &item,
        None,
        Some(&filter),
        None,
        include_episode_file,
        rf_map.as_ref(),
        sj.as_ref(),
        grabbed_eps.as_ref(),
        ruleset.as_deref(),
    )
    .into_iter()
    .next()
    .ok_or_else(|| ArrError::not_found(format!("Episode {id} not found")))?;
    Ok(Json(ep))
}

pub async fn update_episode(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireLibraryManage(principal): ArrRequireLibraryManage,
    ArrId(id): ArrId,
    q: ArrQuery,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    let explicit_series_id = body
        .get("seriesId")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
        .or_else(|| q.get_i64("seriesId").filter(|v| *v > 0));
    let (mut target, item) = if let Some(sid) = explicit_series_id {
        load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(sid), false, "Series")
            .await?
    } else {
        let (t, it, _, _) = find_scoped_episode_target(&runtime, scope, EpisodeId::new(id))
            .await?
            .ok_or_else(|| ArrError::not_found(format!("Episode {id} not found")))?;
        (t, it)
    };
    if !target.episodes.iter().any(|e| e.episode_id.as_i64() == id) {
        return Err(ArrError::not_found(format!("Episode {id} not found")));
    }
    if let Some(monitored) = body.get("monitored").and_then(Value::as_bool) {
        target = runtime
            .targets
            .set_episode_monitoring(target.summary.id, &[EpisodeId::new(id)], monitored)
            .await?;
        let _ = runtime
            .auth
            .record_audit(
                Some(principal.user_id),
                "media.episodes_monitored",
                None,
                audit_ctx,
                Some(json!({
                    "series_id": target.summary.id.as_i64(),
                    "episode_ids": [id],
                    "monitored": monitored,
                    "via": "arr_v3",
                })),
            )
            .await;
    }
    let grabbed_eps = runtime
        .acquisition
        .active_grabbed_episodes_for_targets(&[target.summary.id])
        .await
        .ok();
    let filter = HashSet::from([id]);
    let ep = format_target_episodes_arr(
        &target,
        &item,
        None,
        Some(&filter),
        None,
        false,
        None,
        None,
        grabbed_eps.as_ref(),
        None,
    )
    .into_iter()
    .next()
    .ok_or_else(|| ArrError::not_found(format!("Episode {id} not found")))?;
    Ok(Json(ep))
}

pub async fn monitor_episodes(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireLibraryManage(principal): ArrRequireLibraryManage,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    let allowed_mts = resolve_scope_media_types(&runtime, scope).await?;
    let allows_episodic = allowed_mts
        .as_ref()
        .is_none_or(|mts| mts.contains(&MediaType::Series) || mts.contains(&MediaType::Anime));
    if !allows_episodic || !scope.allows_media_type(MediaType::Series) {
        return Err(ArrError::bad_request(
            "This Arr endpoint is not a Sonarr/series scope",
        ));
    }
    let obj = body
        .as_object()
        .ok_or_else(|| ArrError::bad_request("Request body must be a JSON object"))?;
    let monitored = obj
        .get("monitored")
        .and_then(Value::as_bool)
        .ok_or_else(|| ArrError::bad_request("'monitored' boolean is required"))?;
    let raw_ep_ids = obj
        .get("episodeIds")
        .ok_or_else(|| ArrError::bad_request("'episodeIds' array is required"))?;
    let unique_ep_ids = parse_strict_positive_i64_array(raw_ep_ids, "episodeIds", MAX_EPISODE_IDS)?;
    if unique_ep_ids.is_empty() {
        return Err(ArrError::bad_request(
            "'episodeIds' must be a non-empty array",
        ));
    }
    let explicit_series_id = parse_optional_strict_positive_i64(obj, "seriesId")?;
    let ep_id_set: HashSet<i64> = unique_ep_ids.iter().copied().collect();
    let ep_ids: Vec<EpisodeId> = unique_ep_ids.iter().copied().map(EpisodeId::new).collect();

    if let Some(sid) = explicit_series_id {
        let (target, item) = load_scoped_target_and_item(
            &runtime,
            scope,
            VersionTargetId::new(sid),
            false,
            "Series",
        )
        .await?;
        let owned: HashSet<i64> = target.episodes.iter().map(|e| e.episode_id.as_i64()).collect();
        for &eid in &unique_ep_ids {
            if !owned.contains(&eid) {
                return Err(ArrError::not_found(format!(
                    "Episode {eid} not found on series {sid}"
                )));
            }
        }
        let updated = runtime
            .targets
            .set_episode_monitoring(target.summary.id, &ep_ids, monitored)
            .await?;
        let _ = runtime
            .auth
            .record_audit(
                Some(principal.user_id),
                "media.episodes_monitored",
                None,
                audit_ctx,
                Some(json!({
                    "series_id": target.summary.id.as_i64(),
                    "episode_ids": unique_ep_ids,
                    "monitored": monitored,
                    "via": "arr_v3",
                })),
            )
            .await;
        let grabbed_eps = runtime
            .acquisition
            .active_grabbed_episodes_for_targets(&[updated.summary.id])
            .await
            .ok();
        let out = format_target_episodes_arr(
            &updated,
            &item,
            None,
            Some(&ep_id_set),
            None,
            false,
            None,
            None,
            grabbed_eps.as_ref(),
            None,
        );
        return Ok(Json(Value::Array(out)));
    }

    // Without explicit seriesId, resolve ALL requested episode IDs across in-scope targets
    // BEFORE mutating any target so foreign/missing IDs never cause partial updates.
    let matches = runtime
        .targets
        .find_targets_for_episode_ids(&ep_ids, scope.library_id())
        .await?;
    let mut eps_by_target: HashMap<VersionTargetId, Vec<EpisodeId>> = HashMap::new();
    let mut matched_ep_ids: HashSet<i64> = HashSet::with_capacity(unique_ep_ids.len());
    for (eid, tid, lib_id, media_type) in matches {
        if matches!(media_type, MediaType::Series | MediaType::Anime)
            && scope.allows_library(lib_id, media_type)
        {
            matched_ep_ids.insert(eid.as_i64());
            eps_by_target.entry(tid).or_default().push(eid);
        }
    }
    for &eid in &unique_ep_ids {
        if !matched_ep_ids.contains(&eid) {
            return Err(ArrError::not_found(format!(
                "Episode {eid} not found in scope"
            )));
        }
    }
    let mut ordered_tids: Vec<VersionTargetId> = eps_by_target.keys().copied().collect();
    ordered_tids.sort_by_key(|t| t.as_i64());

    let grabbed_eps = runtime
        .acquisition
        .active_grabbed_episodes_for_targets(&ordered_tids)
        .await
        .ok();
    let mut out = Vec::new();
    for tid in &ordered_tids {
        let matching = eps_by_target.remove(tid).unwrap_or_default();
        let updated = runtime
            .targets
            .set_episode_monitoring(*tid, &matching, monitored)
            .await?;
        let item = runtime
            .catalog
            .get_item(updated.summary.media_item_id)
            .await?;
        out.extend(format_target_episodes_arr(
            &updated,
            &item,
            None,
            Some(&ep_id_set),
            None,
            false,
            None,
            None,
            grabbed_eps.as_ref(),
            None,
        ));
    }
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "media.episodes_monitored",
            None,
            audit_ctx,
            Some(json!({
                "target_ids": ordered_tids.iter().map(|t| t.as_i64()).collect::<Vec<_>>(),
                "episode_ids": unique_ep_ids,
                "monitored": monitored,
                "via": "arr_v3",
            })),
        )
        .await;
    Ok(Json(Value::Array(out)))
}
