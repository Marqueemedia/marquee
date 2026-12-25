//! Arr v3 `/command` and `/rename` handlers dispatching background jobs to `marquee-core`.
//!
//! Owns command routing (`MoviesSearch`, `SeriesSearch`, `SeasonSearch`, `EpisodeSearch`,
//! `RefreshMovie`/`RescanMovie`, `RefreshSeries`/`RescanSeries`, `RenameFiles`, RSS/health sync,
//! and Unpackerr path-scoped `DownloadedMoviesScan`/`DownloadedEpisodesScan` with `path`,
//! `downloadClientId`, and `importMode`) and rename preview translation. Does *not* query SeaORM.
//! Invariants: rejects zero-permission callers pre-body, enforces per-command RBAC +
//! `ALLOWED_ARR_COMMAND_FIELDS`, and confines `path` scans to configured roots.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path};
use std::sync::Arc;
use std::time::Duration as StdDuration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use serde_json::{Map, Value, json};

use marquee_core::jobs::{
    DEDUP_CDH, DEDUP_CONFIG_BACKUP, DEDUP_LIBRARY_SCAN_ALL, DEDUP_MISSING_UPGRADE_SWEEP,
    DEDUP_RSS_SYNC, cdh_path_scan_dedup_key, is_library_job_kind, is_queue_job_kind,
    library_scan_dedup_key, target_search_dedup_key,
};
use marquee_core::{
    AppRuntime, AuthPrincipal, EnqueueJobRequest, JOB_COMPLETED_DOWNLOAD_HANDLING,
    JOB_CONFIG_BACKUP, JOB_LIBRARY_RESCAN, JOB_MISSING_UPGRADE_SWEEP, JOB_ORGANIZE_APPLY,
    JOB_ORGANIZE_APPLY_BULK, JOB_RSS_SYNC, JOB_TARGET_SEARCH, JobView, PageRequest,
};
use marquee_domain::{JobId, JobState, LibraryId, MediaItemId, MediaType, QueueClass, VersionTargetId};

use crate::media::{list_scoped_targets, load_scoped_target_and_item};
use crate::{
    ArrError, ArrId, ArrPrincipal, ArrRequireAnyCommandPermission, ArrScope, ArrScopeExt,
};

use super::MAX_COMMAND_TARGET_IDS;
use super::blocklist::load_scoped_blocklist_entries;

const MAX_COMMAND_NAME_LEN: usize = 128;
const MAX_COMMAND_PATH_LEN: usize = 4096;
const MAX_COMMAND_DOWNLOAD_CLIENT_ID_LEN: usize = 256;
const MAX_COMMAND_LIST_RESULTS: usize = 50;
const MAX_COMMAND_SCAN_PAGES: u64 = 5;
const METADATA_REFRESH_TIMEOUT_SECS: u64 = 10;

const ALLOWED_ARR_COMMAND_FIELDS: &[&str] = &[
    "name",
    "movieId",
    "movieIds",
    "seriesId",
    "seasonNumber",
    "episodeIds",
    "sendUpdatesToClient",
    "isTypeExclusive",
    "files",
    "path",
    "downloadClientId",
    "importMode",
];

const DOWNLOADED_SCAN_ONLY_FIELDS: &[&str] = &["path", "downloadClientId", "importMode"];

fn job_visible_to_principal(job: &JobView, principal: &AuthPrincipal) -> bool {
    if principal.has_permission("system.settings") {
        return true;
    }
    if is_library_job_kind(&job.kind) {
        return true;
    }
    if is_queue_job_kind(&job.kind) {
        return principal.has_permission("queue.view");
    }
    false
}

fn job_visible_in_scope(job: &JobView, scope: ArrScope) -> bool {
    match scope {
        ArrScope::Unified => true,
        ArrScope::Library(lib_id) => {
            job.payload.get("library_id").and_then(Value::as_i64) == Some(lib_id.as_i64())
                || job.payload.get("arr_scope").and_then(Value::as_str)
                    == Some(scope.scope_tag().as_str())
        }
        ArrScope::Radarr => {
            job.payload.get("arr_scope").and_then(Value::as_str) == Some("radarr")
        }
        ArrScope::Sonarr => {
            job.payload.get("arr_scope").and_then(Value::as_str) == Some("sonarr")
        }
    }
}

fn job_state_to_arr_status(state: JobState) -> &'static str {
    match state {
        JobState::Queued => "queued",
        JobState::Running => "started",
        JobState::Succeeded => "completed",
        JobState::Failed => "failed",
        JobState::Cancelled => "aborted",
    }
}

fn job_to_arr_command(job: &JobView) -> Value {
    let arr_name = job
        .payload
        .get("arr_command")
        .and_then(Value::as_str)
        .unwrap_or(&job.kind);
    json!({
        "id": job.id.as_i64(),
        "name": arr_name,
        "commandName": arr_name,
        "message": job.progress_message.clone().or_else(|| job.error_message.clone()),
        "body": job.payload,
        "priority": "normal",
        "status": job_state_to_arr_status(job.state),
        "result": if job.state == JobState::Succeeded { "successful" } else if job.state == JobState::Failed { "unsuccessful" } else { "unknown" },
        "queued": job.created_at,
        "started": job.started_at,
        "ended": job.finished_at,
        "trigger": "manual",
    })
}

fn collect_body_i64_ids(
    body_obj: &Map<String, Value>,
    single_key: &str,
    multi_key: &str,
) -> Vec<i64> {
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    if let Some(id) = body_obj
        .get(single_key)
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
        && seen.insert(id)
    {
        ids.push(id);
    }
    if let Some(arr) = body_obj.get(multi_key).and_then(Value::as_array) {
        for val in arr {
            if let Some(id) = val.as_i64().filter(|v| *v > 0)
                && seen.insert(id)
            {
                ids.push(id);
            }
        }
    }
    ids
}

fn ensure_target_in_scoped_library(
    target_library_id: LibraryId,
    scoped_library_id: Option<i64>,
    label: &str,
    tid: i64,
) -> Result<(), ArrError> {
    if let Some(req_lib) = scoped_library_id
        && target_library_id.as_i64() != req_lib
    {
        return Err(ArrError::not_found(format!("{label} {tid} not found")));
    }
    Ok(())
}

async fn enqueue_arr_command_job(
    runtime: &AppRuntime,
    principal: &AuthPrincipal,
    kind: &str,
    queue_class: QueueClass,
    dedup_key: Option<String>,
    payload: Value,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    let enqueued = runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: kind.to_string(),
            queue_class,
            dedup_key,
            priority: 5,
            payload,
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    let job = runtime.jobs.get(enqueued.job_id).await?;
    Ok((StatusCode::CREATED, Json(job_to_arr_command(&job))))
}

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
        let libs = runtime.libraries.list().await?;
        let episodic_lib_ids: HashSet<i64> = libs
            .iter()
            .filter(|l| {
                matches!(l.media_type, MediaType::Series | MediaType::Anime)
                    && scope.allows_library(l.id, l.media_type)
                    && scoped_library_id.is_none_or(|req_lib| l.id.as_i64() == req_lib)
            })
            .map(|l| l.id.as_i64())
            .collect();
        for s in list_scoped_targets(runtime, scope).await? {
            if !episodic_lib_ids.contains(&s.library_id.as_i64()) {
                continue;
            }
            let detail = runtime.targets.get_target(s.id).await?;
            for ep in &detail.episodes {
                let eid = ep.episode_id.as_i64();
                if needed.contains(&eid) {
                    found.insert(
                        eid,
                        (
                            detail.summary.id,
                            detail.summary.library_id,
                            ep.season_number,
                            ep.episode_number,
                        ),
                    );
                }
            }
            if found.len() == needed.len() {
                break;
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

async fn try_refresh_item_metadata_bounded(runtime: &AppRuntime, media_item_id: MediaItemId) {
    let res = tokio::time::timeout(
        StdDuration::from_secs(METADATA_REFRESH_TIMEOUT_SECS),
        runtime.catalog.refresh_media_metadata(
            media_item_id,
            Some(&runtime.quality),
            &runtime.settings,
        ),
    )
    .await;
    match res {
        Ok(Ok(_)) => {}
        Ok(Err(err)) => {
            tracing::warn!(
                media_item_id = %media_item_id,
                error = %err,
                "arr_v3 command metadata refresh failed; continuing with target rescan"
            );
        }
        Err(_) => {
            tracing::warn!(
                media_item_id = %media_item_id,
                "arr_v3 command metadata refresh timed out; continuing with target rescan"
            );
        }
    }
}

fn canonical_arr_command_name(raw: &str) -> Option<&'static str> {
    const KNOWN: &[&str] = &[
        "Backup",
        "DownloadedMoviesScan",
        "DownloadedEpisodesScan",
        "RefreshMonitoredDownloads",
        "RssSync",
        "MoviesSearch",
        "SeriesSearch",
        "SeasonSearch",
        "EpisodeSearch",
        "MissingMoviesSearch",
        "MissingEpisodeSearch",
        "CutoffUnmetMoviesSearch",
        "CutoffUnmetEpisodeSearch",
        "RefreshMovie",
        "RescanMovie",
        "RefreshSeries",
        "RescanSeries",
        "RescanFolders",
        "RenameFiles",
        "RenameMovie",
        "ClearBlocklist",
    ];
    KNOWN
        .iter()
        .copied()
        .find(|candidate| candidate.eq_ignore_ascii_case(raw))
}

fn require_command_permission(name: &str, principal: &AuthPrincipal) -> Result<(), ArrError> {
    match name {
        "Backup" => principal.require_permission("system.settings")?,
        "DownloadedMoviesScan"
        | "DownloadedEpisodesScan"
        | "RefreshMonitoredDownloads"
        | "RssSync"
        | "MoviesSearch"
        | "SeriesSearch"
        | "SeasonSearch"
        | "EpisodeSearch"
        | "MissingMoviesSearch"
        | "MissingEpisodeSearch"
        | "CutoffUnmetMoviesSearch"
        | "CutoffUnmetEpisodeSearch"
        | "ClearBlocklist" => {
            principal.require_permission("queue.manage")?;
        }
        "RefreshMovie"
        | "RescanMovie"
        | "RefreshSeries"
        | "RescanSeries"
        | "RescanFolders"
        | "RenameFiles"
        | "RenameMovie" => {
            principal.require_permission("library.manage")?;
        }
        _ => unreachable!("canonical_arr_command_name only returns known commands"),
    }
    Ok(())
}

async fn build_sanitized_command_payload(
    runtime: &AppRuntime,
    scope: ArrScope,
    name: &str,
    body_obj: &Map<String, Value>,
) -> Result<(Map<String, Value>, Option<i64>), ArrError> {
    // Build a sanitized base payload so callers cannot smuggle internal JobEngine control fields
    // (such as `version_target_id`, `media_item_id`, or cross-scope `library_id`) to escape scope.
    let is_downloaded_scan = matches!(name, "DownloadedMoviesScan" | "DownloadedEpisodesScan");
    if !is_downloaded_scan {
        for field in DOWNLOADED_SCAN_ONLY_FIELDS {
            if body_obj.contains_key(*field) {
                return Err(ArrError::bad_request(format!(
                    "Field '{field}' is only supported for DownloadedMoviesScan and DownloadedEpisodesScan"
                )));
            }
        }
    }

    let mut base_payload = Map::new();
    for key in ALLOWED_ARR_COMMAND_FIELDS {
        if let Some(val) = body_obj.get(*key) {
            base_payload.insert((*key).to_string(), val.clone());
        }
    }
    base_payload.insert("arr_command".to_string(), json!(name));
    base_payload.insert("arr_scope".to_string(), json!(scope.scope_tag()));

    let req_lib_opt = body_obj
        .get("libraryId")
        .or_else(|| body_obj.get("library_id"))
        .and_then(Value::as_i64);

    if let Some(lib_id) = scope.library_id() {
        if let Some(req_lib) = req_lib_opt
            && req_lib != lib_id.as_i64()
        {
            return Err(ArrError::bad_request(
                "Requested libraryId does not match this library-scoped Arr endpoint",
            ));
        }
        base_payload.insert("library_id".to_string(), json!(lib_id.as_i64()));
    } else if let Some(req_lib) = req_lib_opt {
        if req_lib <= 0 {
            return Err(ArrError::bad_request("Invalid libraryId"));
        }
        let lib = runtime.libraries.get(LibraryId::new(req_lib)).await?;
        if !scope.allows_library(lib.id, lib.media_type) {
            return Err(ArrError::bad_request(
                "Requested libraryId is outside this Arr scope",
            ));
        }
        base_payload.insert("library_id".to_string(), json!(lib.id.as_i64()));
    }

    let scoped_library_id = base_payload.get("library_id").and_then(Value::as_i64);
    Ok((base_payload, scoped_library_id))
}

async fn handle_clear_blocklist_command(
    runtime: &AppRuntime,
    scope: ArrScope,
    scoped_library_id: Option<i64>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    let deleted = if scope == ArrScope::Unified && scoped_library_id.is_none() {
        runtime.acquisition.clear_blocklist().await?
    } else {
        let effective_scope = scoped_library_id
            .map(|id| ArrScope::Library(LibraryId::new(id)))
            .unwrap_or(scope);
        let scoped = load_scoped_blocklist_entries(runtime, effective_scope).await?;
        let mut count = 0u64;
        for (entry, _, _) in scoped {
            runtime
                .acquisition
                .delete_blocklist_entry(entry.id)
                .await?;
            count += 1;
        }
        count
    };
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": 0,
            "name": "ClearBlocklist",
            "commandName": "Clear Blocklist",
            "message": format!("Cleared {deleted} blocklist entries"),
            "status": "completed",
            "result": "successful",
        })),
    ))
}

async fn handle_rename_command(
    runtime: &AppRuntime,
    scope: ArrScope,
    principal: &AuthPrincipal,
    name: &str,
    body_obj: &Map<String, Value>,
    scoped_library_id: Option<i64>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    if runtime
        .importer
        .get_media_management_config()
        .await?
        .read_only_mode
    {
        return Err(ArrError::forbidden(
            "Read-Only Safe Mode is enabled; organize renames are blocked".to_string(),
        ));
    }
    let is_movie = name == "RenameMovie";
    let label = if is_movie { "Movie" } else { "Series" };
    let target_ids = if is_movie {
        collect_body_i64_ids(body_obj, "movieId", "movieIds")
    } else {
        collect_body_i64_ids(body_obj, "seriesId", "seriesIds")
    };
    if target_ids.is_empty() {
        return Err(ArrError::bad_request(
            "Rename command requires movieId/movieIds or seriesId",
        ));
    }
    if target_ids.len() > MAX_COMMAND_TARGET_IDS {
        return Err(ArrError::bad_request(format!(
            "Rename target IDs cannot exceed {MAX_COMMAND_TARGET_IDS} entries"
        )));
    }
    let mut validated_ids = Vec::with_capacity(target_ids.len());
    for tid in target_ids {
        let (detail, _) = load_scoped_target_and_item(
            runtime,
            scope,
            VersionTargetId::new(tid),
            is_movie,
            label,
        )
        .await?;
        ensure_target_in_scoped_library(detail.summary.library_id, scoped_library_id, label, tid)?;
        validated_ids.push(tid);
    }

    let (kind, dedup_key, mut payload) = if validated_ids.len() == 1 {
        let first_tid = validated_ids[0];
        (
            JOB_ORGANIZE_APPLY,
            Some(marquee_core::jobs::organize_apply_dedup_key(
                VersionTargetId::new(first_tid),
            )),
            json!({
                "target_id": first_tid,
                "arr_command": name,
                "arr_scope": scope.scope_tag(),
            }),
        )
    } else {
        (
            JOB_ORGANIZE_APPLY_BULK,
            None,
            json!({
                "target_ids": validated_ids,
                "arr_command": name,
                "arr_scope": scope.scope_tag(),
            }),
        )
    };
    if let Some(lib_id) = scoped_library_id
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("library_id".to_string(), json!(lib_id));
    }
    enqueue_arr_command_job(runtime, principal, kind, QueueClass::DiskIo, dedup_key, payload).await
}

async fn handle_targeted_search_command(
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

async fn handle_sweep_command(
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

async fn handle_targeted_refresh_or_rescan(
    runtime: &AppRuntime,
    scope: ArrScope,
    principal: &AuthPrincipal,
    name: &str,
    body_obj: &Map<String, Value>,
    base_payload: &Map<String, Value>,
    scoped_library_id: Option<i64>,
) -> Result<Option<(StatusCode, Json<Value>)>, ArrError> {
    match name {
        "RefreshMovie" | "RescanMovie" => {
            let movie_ids = collect_body_i64_ids(body_obj, "movieId", "movieIds");
            if movie_ids.is_empty() {
                return Ok(None);
            }
            if movie_ids.len() > MAX_COMMAND_TARGET_IDS {
                return Err(ArrError::bad_request(format!(
                    "movieIds cannot exceed {MAX_COMMAND_TARGET_IDS} entries"
                )));
            }
            let mut validated = Vec::with_capacity(movie_ids.len());
            for mid in movie_ids {
                let pair = load_scoped_target_and_item(
                    runtime,
                    scope,
                    VersionTargetId::new(mid),
                    true,
                    "Movie",
                )
                .await?;
                ensure_target_in_scoped_library(
                    pair.0.summary.library_id,
                    scoped_library_id,
                    "Movie",
                    mid,
                )?;
                validated.push(pair);
            }
            if name == "RefreshMovie" {
                let mut refreshed_items = HashSet::new();
                for (_, item) in &validated {
                    if refreshed_items.insert(item.id) {
                        try_refresh_item_metadata_bounded(runtime, item.id).await;
                    }
                }
            }
            let mut first_job_id = None;
            for (detail, _) in validated {
                let tid = detail.summary.id.as_i64();
                let mut p = base_payload.clone();
                p.insert("version_target_id".to_string(), json!(tid));
                p.insert(
                    "library_id".to_string(),
                    json!(detail.summary.library_id.as_i64()),
                );
                let enqueued = runtime
                    .jobs
                    .enqueue(EnqueueJobRequest {
                        kind: JOB_LIBRARY_RESCAN.to_string(),
                        queue_class: QueueClass::DiskIo,
                        dedup_key: Some(format!("scan:target:{tid}")),
                        priority: 5,
                        payload: Value::Object(p),
                        max_attempts: 1,
                        created_by_user_id: Some(principal.user_id),
                    })
                    .await?;
                if first_job_id.is_none() {
                    first_job_id = Some(enqueued.job_id);
                }
            }
            let job = runtime.jobs.get(first_job_id.unwrap()).await?;
            Ok(Some((StatusCode::CREATED, Json(job_to_arr_command(&job)))))
        }
        "RefreshSeries" | "RescanSeries" => {
            let Some(sid) = body_obj
                .get("seriesId")
                .and_then(Value::as_i64)
                .filter(|v| *v > 0)
            else {
                return Ok(None);
            };
            let (detail, item) = load_scoped_target_and_item(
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
            if name == "RefreshSeries" {
                try_refresh_item_metadata_bounded(runtime, item.id).await;
            }
            let mut p = base_payload.clone();
            p.insert("version_target_id".to_string(), json!(sid));
            p.insert(
                "library_id".to_string(),
                json!(detail.summary.library_id.as_i64()),
            );
            let res = enqueue_arr_command_job(
                runtime,
                principal,
                JOB_LIBRARY_RESCAN,
                QueueClass::DiskIo,
                Some(format!("scan:target:{sid}")),
                Value::Object(p),
            )
            .await?;
            Ok(Some(res))
        }
        _ => Ok(None),
    }
}

async fn handle_downloaded_scan_command(
    runtime: &AppRuntime,
    scope: ArrScope,
    principal: &AuthPrincipal,
    name: &str,
    body_obj: &Map<String, Value>,
    mut base_payload: Map<String, Value>,
    scoped_library_id: Option<i64>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    let is_movie_cmd = name == "DownloadedMoviesScan";
    if is_movie_cmd && !scope.allows_media_type(MediaType::Movie) {
        return Err(ArrError::bad_request(
            "DownloadedMoviesScan is not valid for a Sonarr/series scope",
        ));
    }
    if !is_movie_cmd && !scope.allows_media_type(MediaType::Series) {
        return Err(ArrError::bad_request(
            "DownloadedEpisodesScan is not valid for a Radarr/movie scope",
        ));
    }
    if let Some(lib_id) = scoped_library_id {
        let lib = runtime.libraries.get(LibraryId::new(lib_id)).await?;
        let matches_cmd = if is_movie_cmd {
            lib.media_type == MediaType::Movie
        } else {
            matches!(lib.media_type, MediaType::Series | MediaType::Anime)
        };
        if !matches_cmd {
            return Err(ArrError::bad_request(format!(
                "{name} is not valid for library {lib_id} ({})",
                lib.media_type
            )));
        }
    }

    let import_mode = match body_obj.get("importMode") {
        None | Some(Value::Null) => "auto",
        Some(v) => {
            let raw = v.as_str().map(str::trim).ok_or_else(|| {
                ArrError::bad_request("importMode must be 'Auto', 'Move', or 'Copy'")
            })?;
            if raw.eq_ignore_ascii_case("auto") {
                "auto"
            } else if raw.eq_ignore_ascii_case("move") {
                "move"
            } else if raw.eq_ignore_ascii_case("copy") {
                "copy"
            } else {
                return Err(ArrError::bad_request(format!(
                    "Invalid importMode '{raw}'; expected 'Auto', 'Move', or 'Copy'"
                )));
            }
        }
    };

    let download_client_id = match body_obj.get("downloadClientId") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let raw = v
                .as_str()
                .ok_or_else(|| ArrError::bad_request("downloadClientId must be a string"))?;
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else if trimmed.chars().count() > MAX_COMMAND_DOWNLOAD_CLIENT_ID_LEN
                || trimmed.chars().any(char::is_control)
            {
                return Err(ArrError::bad_request("Invalid downloadClientId"));
            } else {
                Some(trimmed.to_string())
            }
        }
    };

    let scan_path_opt = match body_obj.get("path") {
        None | Some(Value::Null) => None,
        Some(v) => {
            // Path-based scan/import mutates the library and may move or replace existing
            // media files on disk, so unlike parameterless CDH polling it requires both
            // `library.manage` and `library.delete` permissions.
            principal.require_permission("library.manage")?;
            principal.require_permission("library.delete")?;
            if runtime
                .importer
                .get_media_management_config()
                .await?
                .read_only_mode
            {
                return Err(ArrError::forbidden(
                    "Read-Only Safe Mode is enabled; filesystem imports are blocked".to_string(),
                ));
            }
            let raw = v
                .as_str()
                .ok_or_else(|| ArrError::bad_request("path must be a non-empty string"))?;
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || trimmed.chars().count() > MAX_COMMAND_PATH_LEN
                || trimmed.chars().any(char::is_control)
            {
                return Err(ArrError::bad_request(
                    "path must be a non-empty string without control characters",
                ));
            }
            let scan_path = Path::new(trimmed);
            if !scan_path.is_absolute()
                || scan_path
                    .components()
                    .any(|c| matches!(c, Component::ParentDir))
            {
                return Err(ArrError::bad_request(
                    "path must be an absolute path without '..' components",
                ));
            }
            runtime
                .ensure_path_within_configured_roots(
                    principal,
                    scan_path,
                    "Scanning download paths outside configured library root folders or remote path mappings requires system.settings permission",
                )
                .await?;
            Some(trimmed.to_string())
        }
    };

    let dedup_key = if let Some(scan_path) = scan_path_opt {
        base_payload.insert("scan_path".to_string(), json!(scan_path));
        base_payload.insert("import_mode".to_string(), json!(import_mode));
        if let Some(dcid) = download_client_id {
            base_payload.insert("download_client_id".to_string(), json!(dcid));
        }
        Some(cdh_path_scan_dedup_key(
            &scan_path,
            &scope.scope_tag(),
            name,
            scoped_library_id,
        ))
    } else {
        Some(DEDUP_CDH.to_string())
    };

    enqueue_arr_command_job(
        runtime,
        principal,
        JOB_COMPLETED_DOWNLOAD_HANDLING,
        QueueClass::DiskIo,
        dedup_key,
        Value::Object(base_payload),
    )
    .await
}

pub async fn run_command(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireAnyCommandPermission(principal): ArrRequireAnyCommandPermission,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    let Some(body_obj) = body.as_object() else {
        return Err(ArrError::bad_request("Command body must be a JSON object"));
    };
    let raw_name = body_obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ArrError::bad_request("Command 'name' is required"))?;
    if raw_name.chars().count() > MAX_COMMAND_NAME_LEN || raw_name.chars().any(char::is_control) {
        return Err(ArrError::bad_request("Invalid command 'name'"));
    }
    let Some(name) = canonical_arr_command_name(raw_name) else {
        return Err(ArrError::bad_request(format!(
            "Unsupported Arr v3 command '{raw_name}'"
        )));
    };

    // Check RBAC BEFORE validating command arguments so unauthorized callers always get 403.
    require_command_permission(name, &principal)?;

    let (base_payload, scoped_library_id) =
        build_sanitized_command_payload(&runtime, scope, name, body_obj).await?;

    match name {
        "ClearBlocklist" => handle_clear_blocklist_command(&runtime, scope, scoped_library_id).await,
        "RenameFiles" | "RenameMovie" => {
            handle_rename_command(&runtime, scope, &principal, name, body_obj, scoped_library_id)
                .await
        }
        "MoviesSearch" | "SeriesSearch" | "SeasonSearch" | "EpisodeSearch" => {
            handle_targeted_search_command(
                &runtime,
                scope,
                &principal,
                name,
                body_obj,
                base_payload,
                scoped_library_id,
            )
            .await
        }
        "MissingMoviesSearch"
        | "CutoffUnmetMoviesSearch"
        | "MissingEpisodeSearch"
        | "CutoffUnmetEpisodeSearch" => {
            handle_sweep_command(&runtime, scope, &principal, name, base_payload).await
        }
        "RefreshMovie" | "RescanMovie" | "RefreshSeries" | "RescanSeries" => {
            if let Some(res) = handle_targeted_refresh_or_rescan(
                &runtime,
                scope,
                &principal,
                name,
                body_obj,
                &base_payload,
                scoped_library_id,
            )
            .await?
            {
                return Ok(res);
            }
            let dedup_key = Some(
                scoped_library_id
                    .map(library_scan_dedup_key)
                    .unwrap_or_else(|| DEDUP_LIBRARY_SCAN_ALL.to_string()),
            );
            enqueue_arr_command_job(
                &runtime,
                &principal,
                JOB_LIBRARY_RESCAN,
                QueueClass::DiskIo,
                dedup_key,
                Value::Object(base_payload),
            )
            .await
        }
        "DownloadedMoviesScan" | "DownloadedEpisodesScan" => {
            handle_downloaded_scan_command(
                &runtime,
                scope,
                &principal,
                name,
                body_obj,
                base_payload,
                scoped_library_id,
            )
            .await
        }
        "RescanFolders" | "RefreshMonitoredDownloads" | "RssSync" | "Backup" => {
            let (job_kind, queue_class, dedup_key) = match name {
                "RescanFolders" => (
                    JOB_LIBRARY_RESCAN,
                    QueueClass::DiskIo,
                    Some(
                        scoped_library_id
                            .map(library_scan_dedup_key)
                            .unwrap_or_else(|| DEDUP_LIBRARY_SCAN_ALL.to_string()),
                    ),
                ),
                "RefreshMonitoredDownloads" => (
                    JOB_COMPLETED_DOWNLOAD_HANDLING,
                    QueueClass::DiskIo,
                    Some(DEDUP_CDH.to_string()),
                ),
                "RssSync" => (
                    JOB_RSS_SYNC,
                    QueueClass::ExternalApi,
                    Some(DEDUP_RSS_SYNC.to_string()),
                ),
                "Backup" => (
                    JOB_CONFIG_BACKUP,
                    QueueClass::DiskIo,
                    Some(DEDUP_CONFIG_BACKUP.to_string()),
                ),
                _ => unreachable!(),
            };
            enqueue_arr_command_job(
                &runtime,
                &principal,
                job_kind,
                queue_class,
                dedup_key,
                Value::Object(base_payload),
            )
            .await
        }
        _ => Err(ArrError::bad_request(format!(
            "Unsupported Arr v3 command '{name}'"
        ))),
    }
}

pub async fn list_commands(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let mut out = Vec::new();
    for page_num in 1..=MAX_COMMAND_SCAN_PAGES {
        let page = runtime
            .jobs
            .list(
                PageRequest {
                    page: Some(page_num),
                    page_size: Some(100),
                },
                None,
                None,
            )
            .await?;
        for job in &page.items {
            if job_visible_in_scope(job, scope) && job_visible_to_principal(job, &principal) {
                out.push(job_to_arr_command(job));
                if out.len() >= MAX_COMMAND_LIST_RESULTS {
                    return Ok(Json(Value::Array(out)));
                }
            }
        }
        if !page.has_more {
            break;
        }
    }
    Ok(Json(Value::Array(out)))
}

pub async fn get_command(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let job = runtime.jobs.get(JobId::new(id)).await?;
    if !job_visible_in_scope(&job, scope) || !job_visible_to_principal(&job, &principal) {
        return Err(ArrError::not_found(format!("Command {id} not found")));
    }
    Ok(Json(job_to_arr_command(&job)))
}
