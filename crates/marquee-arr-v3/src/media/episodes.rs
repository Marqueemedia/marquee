//! Arr v3 `/episode` listing, detail, update, and `/episode/monitor` handlers.
//!
//! Owns translating Sonarr episode queries and monitoring updates into `marquee-core` target and
//! catalog views, plus `format_single_episode_arr` for sibling modules. Does *not* own episode
//! metadata sync or file records (`media/files.rs`, `marquee-core::targets`).
//! Invariant: enforces `library.view`/`library.manage`, `ArrScope` checks, and `MAX_EPISODE_IDS` (500) cap.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::{Json, extract::State};
use serde::Deserialize;
use serde_json::{Value, json};

use marquee_core::{AppRuntime, MediaFileView, MediaItemDetail, VersionTargetDetail};
use marquee_domain::{EpisodeId, MediaFileId, MediaType, VersionTargetId};

use super::{
    episode_file_to_arr_json, find_scoped_episode_target, format_arr_utc_datetime, join_abs_path,
    list_scoped_targets, load_scoped_target_and_item, root_folder_path_map,
};
use crate::{ArrError, ArrId, ArrPrincipal, ArrQuery, ArrScopeExt};

const MAX_EPISODE_IDS: usize = 500;

fn format_target_episodes_arr(
    target: &VersionTargetDetail,
    item: &MediaItemDetail,
    season_filter: Option<i32>,
    ep_id_filter: Option<&HashSet<i64>>,
    episode_file_id_filter: Option<i64>,
    include_episode_file: bool,
    rf_map: Option<&HashMap<i64, String>>,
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
        let mut obj = json!({
            "id": tep.episode_id.as_i64(),
            "seriesId": target.summary.id.as_i64(),
            "tvdbId": 0,
            "episodeFileId": file_id,
            "seasonNumber": tep.season_number,
            "episodeNumber": tep.episode_number,
            "title": meta.and_then(|m| m.title.clone()).unwrap_or_default(),
            "overview": meta.and_then(|m| m.overview.clone()).unwrap_or_default(),
            "hasFile": tep.has_file,
            "monitored": tep.monitored,
        });
        if let Some(map) = obj.as_object_mut() {
            if let Some(abs_num) = meta.and_then(|m| m.absolute_number) {
                map.insert("absoluteEpisodeNumber".to_string(), json!(abs_num));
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
                    ),
                );
            }
        }
        out.push(obj);
    }
    out
}

pub(crate) fn format_single_episode_arr(
    target: &VersionTargetDetail,
    item: &MediaItemDetail,
    episode_id: i64,
    include_episode_file: bool,
    rf_map: Option<&HashMap<i64, String>>,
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

    if let Some(ref allow) = ep_filter
        && allow.len() > MAX_EPISODE_IDS
    {
        return Err(ArrError::bad_request(format!(
            "episodeIds cannot exceed {MAX_EPISODE_IDS} entries"
        )));
    }

    let rf_map = if include_episode_file {
        let libs = runtime.libraries.list().await?;
        Some(root_folder_path_map(&libs))
    } else {
        None
    };

    if let Some(sid) = series_id {
        let (target, item) =
            load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(sid), false, "Series")
                .await?;
        let out = format_target_episodes_arr(
            &target,
            &item,
            season_number,
            ep_filter.as_ref(),
            episode_file_id,
            include_episode_file,
            rf_map.as_ref(),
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
        let out = format_target_episodes_arr(
            &target,
            &item,
            season_number,
            ep_filter.as_ref(),
            Some(ef_id),
            include_episode_file,
            rf_map.as_ref(),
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
    let libs = runtime.libraries.list().await?;
    let rf_map = if include_episode_file {
        Some(root_folder_path_map(&libs))
    } else {
        None
    };
    let episodic_lib_ids: HashSet<i64> = libs
        .iter()
        .filter(|l| {
            matches!(l.media_type, MediaType::Series | MediaType::Anime)
                && scope.allows_library(l.id, l.media_type)
        })
        .map(|l| l.id.as_i64())
        .collect();
    let mut out = Vec::new();
    for s in list_scoped_targets(&runtime, scope).await? {
        if !episodic_lib_ids.contains(&s.library_id.as_i64()) {
            continue;
        }
        let detail = runtime.targets.get_target(s.id).await?;
        let matches_any = detail
            .episodes
            .iter()
            .any(|e| allow.contains(&e.episode_id.as_i64()));
        if matches_any {
            let item = runtime.catalog.get_item(detail.summary.media_item_id).await?;
            out.extend(format_target_episodes_arr(
                &detail,
                &item,
                season_number,
                Some(allow),
                None,
                include_episode_file,
                rf_map.as_ref(),
            ));
        }
    }
    Ok(Json(Value::Array(out)))
}

pub async fn get_episode(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let include_episode_file = q.get_bool("includeEpisodeFile").unwrap_or(false);
    let (target, item, _, _) = find_scoped_episode_target(&runtime, scope, EpisodeId::new(id))
        .await?
        .ok_or_else(|| ArrError::not_found(format!("Episode {id} not found")))?;
    let rf_map = if include_episode_file {
        let libs = runtime.libraries.list().await?;
        Some(root_folder_path_map(&libs))
    } else {
        None
    };
    let filter = HashSet::from([id]);
    let ep = format_target_episodes_arr(
        &target,
        &item,
        None,
        Some(&filter),
        None,
        include_episode_file,
        rf_map.as_ref(),
    )
    .into_iter()
    .next()
    .ok_or_else(|| ArrError::not_found(format!("Episode {id} not found")))?;
    Ok(Json(ep))
}

pub async fn update_episode(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.manage")?;
    let (mut target, item, _, _) =
        find_scoped_episode_target(&runtime, scope, EpisodeId::new(id))
            .await?
            .ok_or_else(|| ArrError::not_found(format!("Episode {id} not found")))?;
    if let Some(monitored) = body.get("monitored").and_then(Value::as_bool) {
        target = runtime
            .targets
            .set_episode_monitoring(target.summary.id, &[EpisodeId::new(id)], monitored)
            .await?;
    }
    let filter = HashSet::from([id]);
    let ep = format_target_episodes_arr(&target, &item, None, Some(&filter), None, false, None)
        .into_iter()
        .next()
        .ok_or_else(|| ArrError::not_found(format!("Episode {id} not found")))?;
    Ok(Json(ep))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpisodeMonitorBody {
    pub episode_ids: Vec<i64>,
    pub monitored: bool,
    pub series_id: Option<i64>,
}

pub async fn monitor_episodes(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Json(body): Json<EpisodeMonitorBody>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.manage")?;
    if body.episode_ids.len() > MAX_EPISODE_IDS {
        return Err(ArrError::bad_request(format!(
            "episodeIds cannot exceed {MAX_EPISODE_IDS} entries"
        )));
    }
    if body.episode_ids.is_empty() {
        return Ok(Json(Value::Array(Vec::new())));
    }
    let ep_id_set: HashSet<i64> = body.episode_ids.iter().copied().collect();
    let ep_ids: Vec<EpisodeId> = ep_id_set.iter().copied().map(EpisodeId::new).collect();

    if let Some(sid) = body.series_id {
        let (target, item) = load_scoped_target_and_item(
            &runtime,
            scope,
            VersionTargetId::new(sid),
            false,
            "Series",
        )
        .await?;
        let updated = runtime
            .targets
            .set_episode_monitoring(target.summary.id, &ep_ids, body.monitored)
            .await?;
        let out = format_target_episodes_arr(
            &updated,
            &item,
            None,
            Some(&ep_id_set),
            None,
            false,
            None,
        );
        return Ok(Json(Value::Array(out)));
    }

    // Without explicit seriesId, update matching episodic targets in scope that contain any of these episodes.
    let libs = runtime.libraries.list().await?;
    let episodic_lib_ids: HashSet<i64> = libs
        .iter()
        .filter(|l| {
            matches!(l.media_type, MediaType::Series | MediaType::Anime)
                && scope.allows_library(l.id, l.media_type)
        })
        .map(|l| l.id.as_i64())
        .collect();
    let mut out = Vec::new();
    for s in list_scoped_targets(&runtime, scope).await? {
        if !episodic_lib_ids.contains(&s.library_id.as_i64()) {
            continue;
        }
        let detail = runtime.targets.get_target(s.id).await?;
        let matching: Vec<EpisodeId> = detail
            .episodes
            .iter()
            .filter(|e| ep_id_set.contains(&e.episode_id.as_i64()))
            .map(|e| e.episode_id)
            .collect();
        if !matching.is_empty() {
            let updated = runtime
                .targets
                .set_episode_monitoring(s.id, &matching, body.monitored)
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
            ));
        }
    }
    Ok(Json(Value::Array(out)))
}
