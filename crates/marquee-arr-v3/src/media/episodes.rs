use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::{
    Json,
    extract::{Query, State},
};
use serde::Deserialize;
use serde_json::{Value, json};

use marquee_core::{AppRuntime, MediaItemDetail, VersionTargetDetail};
use marquee_domain::{EpisodeId, MediaType, VersionTargetId};

use super::{list_scoped_targets, load_scoped_target_and_item, parse_csv_i64_set};
use crate::{ArrError, ArrPrincipal, ArrScopeExt};

const MAX_EPISODE_IDS: usize = 500;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpisodeListQuery {
    pub series_id: Option<i64>,
    pub season_number: Option<i32>,
    pub episode_ids: Option<String>,
}

fn format_target_episodes_arr(
    target: &VersionTargetDetail,
    item: &MediaItemDetail,
    season_filter: Option<i32>,
    ep_id_filter: Option<&HashSet<i64>>,
) -> Vec<Value> {
    let mut ep_meta: HashMap<i64, &marquee_core::EpisodeView> = HashMap::new();
    for season in &item.seasons {
        for ep in &season.episodes {
            ep_meta.insert(ep.id.as_i64(), ep);
        }
    }
    let mut ep_to_file_id: HashMap<i64, i64> = HashMap::new();
    for f in &target.files {
        for eid in &f.episode_ids {
            ep_to_file_id.insert(eid.as_i64(), f.id.as_i64());
        }
    }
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
        let meta = ep_meta.get(&tep.episode_id.as_i64()).copied();
        let file_id = ep_to_file_id
            .get(&tep.episode_id.as_i64())
            .copied()
            .unwrap_or(0);
        out.push(json!({
            "id": tep.episode_id.as_i64(),
            "seriesId": target.summary.id.as_i64(),
            "episodeFileId": file_id,
            "seasonNumber": tep.season_number,
            "episodeNumber": tep.episode_number,
            "absoluteEpisodeNumber": meta.and_then(|m| m.absolute_number),
            "title": meta.and_then(|m| m.title.clone()).unwrap_or_default(),
            "overview": meta.and_then(|m| m.overview.clone()).unwrap_or_default(),
            "airDate": meta.and_then(|m| m.air_date.clone()),
            "airDateUtc": meta.and_then(|m| m.air_timestamp),
            "hasFile": tep.has_file,
            "monitored": tep.monitored,
        }));
    }
    out
}

pub async fn list_episodes(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Query(q): Query<EpisodeListQuery>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let ep_filter = parse_csv_i64_set(q.episode_ids.as_deref());
    if let Some(series_id) = q.series_id {
        let (target, item) = load_scoped_target_and_item(
            &runtime,
            scope,
            VersionTargetId::new(series_id),
            false,
            "Series",
        )
        .await?;
        let out = format_target_episodes_arr(&target, &item, q.season_number, ep_filter.as_ref());
        return Ok(Json(Value::Array(out)));
    }

    // Support Sonarr's `GET /episode?episodeIds=1,2` without explicit `seriesId`.
    let Some(ref allow) = ep_filter else {
        return Ok(Json(Value::Array(Vec::new())));
    };
    if allow.len() > MAX_EPISODE_IDS {
        return Err(ArrError::bad_request(format!(
            "episodeIds cannot exceed {MAX_EPISODE_IDS} entries"
        )));
    }
    if !scope.allows_media_type(MediaType::Series) {
        return Ok(Json(Value::Array(Vec::new())));
    }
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
        let matches_any = detail
            .episodes
            .iter()
            .any(|e| allow.contains(&e.episode_id.as_i64()));
        if matches_any {
            let item = runtime.catalog.get_item(detail.summary.media_item_id).await?;
            out.extend(format_target_episodes_arr(
                &detail,
                &item,
                q.season_number,
                Some(allow),
            ));
        }
    }
    Ok(Json(Value::Array(out)))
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
        let out = format_target_episodes_arr(&updated, &item, None, Some(&ep_id_set));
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
            ));
        }
    }
    Ok(Json(Value::Array(out)))
}
