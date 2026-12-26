//! Arr v3 targeted search and missing/cutoff sweep command handlers.
//!
//! Owns `MoviesSearch`, `SeriesSearch`, `SeasonSearch`, `EpisodeSearch`, and
//! `Missing*`/`CutoffUnmet*` sweep command dispatch. Does *not* own library refreshes (`library.rs`)
//! or downloaded-folder scans (`downloaded_scan.rs`).
//! Invariant: uses indexed `find_targets_for_episode_ids` and enforces `MAX_COMMAND_TARGET_IDS`.

use std::collections::{HashMap, HashSet};

use axum::Json;
use axum::http::StatusCode;
use serde_json::{Map, Value, json};

use marquee_core::jobs::{DEDUP_MISSING_UPGRADE_SWEEP, target_search_dedup_key};
use marquee_core::{AppRuntime, AuthPrincipal, JOB_MISSING_UPGRADE_SWEEP, JOB_TARGET_SEARCH};
use marquee_domain::{EpisodeId, LibraryId, MediaType, QueueClass, VersionTargetId};

use crate::media::load_scoped_target_and_item;
use crate::{ArrError, ArrScope};

use super::super::MAX_COMMAND_TARGET_IDS;
use super::{collect_body_i64_ids, enqueue_arr_command_job, ensure_target_in_scoped_library};

async fn resolve_scoped_episode_search_targets(
    runtime: &AppRuntime,
    scope: ArrScope,
    scoped_library_id: Option<i64>,
    series_id: Option<i64>,
    episode_ids: &[i64],
) -> Result<Vec<(VersionTargetId, LibraryId, i32, i32)>, ArrError> {
    if !scope.allows_media_type(MediaType::Series) {
        return Err(ArrError::not_found(
            "Requested episodes are outside this Arr scope",
        ));
    }

    let mut found: HashMap<i64, (VersionTargetId, LibraryId, i32, i32)> =
        HashMap::with_capacity(episode_ids.len());
    let needed: HashSet<i64> = episode_ids.iter().copied().collect();

    if let Some(sid) = series_id {
        let (target, _) =
            load_scoped_target_and_item(runtime, scope, VersionTargetId::new(sid), false, "Series")
                .await?;
        ensure_target_in_scoped_library(
            target.summary.library_id,
            scoped_library_id,
            "Series",
            sid,
        )?;
        for ep in &target.episodes {
            let eid = ep.episode_id.as_i64();
            if needed.contains(&eid) {
                found.insert(
                    eid,
                    (
                        target.summary.id,
                        target.summary.library_id,
                        ep.season_number,
                        ep.episode_number,
                    ),
                );
            }
        }
    } else {
        let ep_id_vals: Vec<EpisodeId> = episode_ids.iter().copied().map(EpisodeId::new).collect();
        let lib_filter = scoped_library_id
            .map(LibraryId::new)
            .or_else(|| scope.library_id());
        let matches = runtime
            .targets
            .find_targets_for_episode_ids(&ep_id_vals, lib_filter)
            .await?;
        let mut candidate_tids: Vec<VersionTargetId> = Vec::new();
        let mut seen_tids: HashSet<VersionTargetId> = HashSet::new();
        for (_, tid, lib_id, media_type) in matches {
            if matches!(media_type, MediaType::Series | MediaType::Anime)
                && scope.allows_library(lib_id, media_type)
                && scoped_library_id.is_none_or(|req| lib_id.as_i64() == req)
                && seen_tids.insert(tid)
            {
                candidate_tids.push(tid);
            }
        }
        let pairs = runtime
            .targets
            .load_arr_targets_batch(&candidate_tids, true)
            .await?;
        for (detail, _) in pairs {
            for ep in &detail.episodes {
                let eid = ep.episode_id.as_i64();
                if needed.contains(&eid) {
                    found.entry(eid).or_insert((
                        detail.summary.id,
                        detail.summary.library_id,
                        ep.season_number,
                        ep.episode_number,
                    ));
                }
            }
        }
    }

    let mut out = Vec::with_capacity(episode_ids.len());
    for eid in episode_ids {
        let Some(entry) = found.get(eid).copied() else {
            return Err(ArrError::not_found(format!(
                "Episode {eid} not found in scope"
            )));
        };
        out.push(entry);
    }
    Ok(out)
}

pub(super) async fn handle_targeted_search_command(
    runtime: &AppRuntime,
    scope: ArrScope,
    principal: &AuthPrincipal,
    name: &str,
    body_obj: &Map<String, Value>,
    mut base_payload: Map<String, Value>,
    scoped_library_id: Option<i64>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    let dedup_key = match name {
        "MoviesSearch" => {
            let movie_ids = collect_body_i64_ids(body_obj, "movieId", "movieIds");
            if movie_ids.is_empty() {
                return Err(ArrError::bad_request(
                    "MoviesSearch requires at least one movieId or movieIds entry",
                ));
            }
            if movie_ids.len() > MAX_COMMAND_TARGET_IDS {
                return Err(ArrError::bad_request(format!(
                    "movieIds cannot exceed {MAX_COMMAND_TARGET_IDS} entries"
                )));
            }
            let mut validated = Vec::with_capacity(movie_ids.len());
            for mid in movie_ids {
                let (detail, _) = load_scoped_target_and_item(
                    runtime,
                    scope,
                    VersionTargetId::new(mid),
                    true,
                    "Movie",
                )
                .await?;
                ensure_target_in_scoped_library(
                    detail.summary.library_id,
                    scoped_library_id,
                    "Movie",
                    mid,
                )?;
                validated.push(detail.summary);
            }
            if validated.len() == 1 {
                let tid = validated[0].id.as_i64();
                base_payload.insert("version_target_id".to_string(), json!(tid));
                base_payload.insert(
                    "library_id".to_string(),
                    json!(validated[0].library_id.as_i64()),
                );
                Some(target_search_dedup_key(tid))
            } else {
                let tids: Vec<i64> = validated.iter().map(|s| s.id.as_i64()).collect();
                base_payload.insert("version_target_ids".to_string(), json!(tids));
                None
            }
        }
        "SeriesSearch" => {
            let sid = body_obj
                .get("seriesId")
                .and_then(Value::as_i64)
                .filter(|v| *v > 0)
                .ok_or_else(|| ArrError::bad_request("SeriesSearch requires 'seriesId'"))?;
            let (detail, _) = load_scoped_target_and_item(
                runtime,
                scope,
                VersionTargetId::new(sid),
                false,
                "Series",
            )
            .await?;
            ensure_target_in_scoped_library(
                detail.summary.library_id,
                scoped_library_id,
                "Series",
                sid,
            )?;
            base_payload.insert("version_target_id".to_string(), json!(sid));
            base_payload.insert(
                "library_id".to_string(),
                json!(detail.summary.library_id.as_i64()),
            );
            Some(target_search_dedup_key(sid))
        }
        "SeasonSearch" => {
            let sid = body_obj
                .get("seriesId")
                .and_then(Value::as_i64)
                .filter(|v| *v > 0)
                .ok_or_else(|| ArrError::bad_request("SeasonSearch requires 'seriesId'"))?;
            let season_num = body_obj
                .get("seasonNumber")
                .and_then(Value::as_i64)
                .and_then(|v| i32::try_from(v).ok())
                .filter(|v| *v >= 0)
                .ok_or_else(|| ArrError::bad_request("SeasonSearch requires 'seasonNumber'"))?;
            let (detail, _) = load_scoped_target_and_item(
                runtime,
                scope,
                VersionTargetId::new(sid),
                false,
                "Series",
            )
            .await?;
            ensure_target_in_scoped_library(
                detail.summary.library_id,
                scoped_library_id,
                "Series",
                sid,
            )?;
            base_payload.insert("version_target_id".to_string(), json!(sid));
            base_payload.insert("season".to_string(), json!(season_num));
            base_payload.insert(
                "library_id".to_string(),
                json!(detail.summary.library_id.as_i64()),
            );
            Some(format!("target_search:{sid}:s{season_num}"))
        }
        "EpisodeSearch" => {
            let ep_ids = collect_body_i64_ids(body_obj, "episodeId", "episodeIds");
            if ep_ids.is_empty() {
                return Err(ArrError::bad_request(
                    "EpisodeSearch requires non-empty 'episodeIds'",
                ));
            }
            if ep_ids.len() > MAX_COMMAND_TARGET_IDS {
                return Err(ArrError::bad_request(format!(
                    "episodeIds cannot exceed {MAX_COMMAND_TARGET_IDS} entries"
                )));
            }
            let req_series_id = body_obj
                .get("seriesId")
                .and_then(Value::as_i64)
                .filter(|v| *v > 0);
            let mapped = resolve_scoped_episode_search_targets(
                runtime,
                scope,
                scoped_library_id,
                req_series_id,
                &ep_ids,
            )
            .await?;
            if mapped.len() == 1 {
                let (tid, lib_id, s, e) = mapped[0];
                base_payload.insert("version_target_id".to_string(), json!(tid.as_i64()));
                base_payload.insert("season".to_string(), json!(s));
                base_payload.insert("episode".to_string(), json!(e));
                base_payload.insert("library_id".to_string(), json!(lib_id.as_i64()));
                Some(format!("target_search:{}:s{s}:e{e}", tid.as_i64()))
            } else {
                let targets_json: Vec<Value> = mapped
                    .iter()
                    .map(|(tid, _, s, e)| {
                        json!({
                            "version_target_id": tid.as_i64(),
                            "season": s,
                            "episode": e,
                        })
                    })
                    .collect();
                base_payload.insert("search_targets".to_string(), Value::Array(targets_json));
                if scoped_library_id.is_none()
                    && mapped
                        .iter()
                        .all(|(_, lib_id, _, _)| *lib_id == mapped[0].1)
                {
                    base_payload.insert("library_id".to_string(), json!(mapped[0].1.as_i64()));
                }
                None
            }
        }
        _ => unreachable!("handle_targeted_search_command only called for targeted search commands"),
    };

    enqueue_arr_command_job(
        runtime,
        principal,
        JOB_TARGET_SEARCH,
        QueueClass::ExternalApi,
        dedup_key,
        Value::Object(base_payload),
    )
    .await
}

pub(super) async fn handle_sweep_command(
    runtime: &AppRuntime,
    scope: ArrScope,
    principal: &AuthPrincipal,
    name: &str,
    mut base_payload: Map<String, Value>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    let is_movie_cmd = matches!(name, "MissingMoviesSearch" | "CutoffUnmetMoviesSearch");
    let is_cutoff = matches!(name, "CutoffUnmetMoviesSearch" | "CutoffUnmetEpisodeSearch");
    if is_movie_cmd && !scope.allows_media_type(MediaType::Movie) {
        return Err(ArrError::bad_request(
            "Movie search command is not valid for a Sonarr/series scope",
        ));
    }
    if !is_movie_cmd && !scope.allows_media_type(MediaType::Series) {
        return Err(ArrError::bad_request(
            "Episode search command is not valid for a Radarr/movie scope",
        ));
    }
    let mts = if is_movie_cmd {
        json!(["movie"])
    } else {
        json!(["series", "anime"])
    };
    base_payload.insert("media_types".to_string(), mts);
    base_payload.insert(
        "sweep_mode".to_string(),
        json!(if is_cutoff { "cutoff" } else { "missing" }),
    );
    let dedup_key = Some(format!(
        "{DEDUP_MISSING_UPGRADE_SWEEP}:{}:{name}",
        scope.scope_tag()
    ));
    enqueue_arr_command_job(
        runtime,
        principal,
        JOB_MISSING_UPGRADE_SWEEP,
        QueueClass::ExternalApi,
        dedup_key,
        Value::Object(base_payload),
    )
    .await
}
