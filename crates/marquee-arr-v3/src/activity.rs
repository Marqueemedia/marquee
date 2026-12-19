use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration as StdDuration;

use axum::{
    Json,
    extract::State,
    http::StatusCode,
};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use marquee_core::jobs::{
    DEDUP_CDH, DEDUP_CONFIG_BACKUP, DEDUP_LIBRARY_SCAN_ALL, DEDUP_MISSING_UPGRADE_SWEEP,
    DEDUP_RSS_SYNC, library_scan_dedup_key, target_search_dedup_key,
};
use marquee_core::{
    ActivityHistoryFilter, ActivityHistoryView, AppRuntime, AuthPrincipal, BlocklistEntryView,
    CoreError, EnqueueJobRequest, EvaluatedReleaseView, GrabReleaseRequest, ImportFileRequest,
    ImportMode, JOB_COLLECTION_SYNC, JOB_COMPLETED_DOWNLOAD_HANDLING, JOB_CONFIG_BACKUP,
    JOB_LIBRARY_RESCAN, JOB_LIBRARY_SCAN, JOB_LIBRARY_SCAN_ALL, JOB_METADATA_REFRESH,
    JOB_MISSING_UPGRADE_SWEEP, JOB_ORGANIZE_APPLY, JOB_ORGANIZE_APPLY_BULK,
    JOB_ROUTING_RECONCILE_APPLY, JOB_RSS_SYNC, JOB_TARGET_MOVE, JOB_TARGET_SEARCH, JobView,
    PageRequest, TargetListFilter, WantedFilter,
};
use marquee_domain::{
    ActivityEventType, ActivityHistoryId, BlocklistId, DownloadProtocol, DownloadState, EpisodeId,
    IndexerId, JobId, JobState, LibraryId, MediaItemId, MediaType, QueueClass, VersionTargetId,
};

use crate::media::{
    arr_quality_payload, find_scoped_episode_target, format_arr_utc_datetime,
    format_single_episode_arr, list_scoped_targets, list_targets_with_filter,
    load_scoped_target_and_item, load_target_detail_and_item_map, movie_to_arr_json,
    series_to_arr_json,
};
use crate::quality::indexer_flag_name_to_id;
use crate::{ArrError, ArrId, ArrPrincipal, ArrQuery, ArrScope, ArrScopeExt};

const MAX_COMMAND_NAME_LEN: usize = 128;
const MAX_COMMAND_LIST_RESULTS: usize = 50;
const MAX_COMMAND_SCAN_PAGES: u64 = 5;
const MAX_CALENDAR_SPAN_DAYS: i64 = 366;
const MAX_COMMAND_TARGET_IDS: usize = 200;
const MAX_HISTORY_FILTER_SCAN_PAGES: u64 = 20;
const MAX_BLOCKLIST_SCAN_PAGES: u64 = 20;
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
];

fn scope_media_types(scope: ArrScope) -> Option<Vec<MediaType>> {
    match scope {
        ArrScope::Radarr => Some(vec![MediaType::Movie]),
        ArrScope::Sonarr => Some(vec![MediaType::Series, MediaType::Anime]),
        ArrScope::Unified | ArrScope::Library(_) => None,
    }
}

fn is_library_job_kind(kind: &str) -> bool {
    kind.starts_with("library.")
        || matches!(
            kind,
            JOB_LIBRARY_SCAN
                | JOB_LIBRARY_RESCAN
                | JOB_LIBRARY_SCAN_ALL
                | JOB_ORGANIZE_APPLY
                | JOB_ORGANIZE_APPLY_BULK
                | JOB_ROUTING_RECONCILE_APPLY
                | JOB_TARGET_MOVE
                | JOB_TARGET_SEARCH
                | JOB_COLLECTION_SYNC
                | JOB_METADATA_REFRESH
        )
}

fn is_queue_job_kind(kind: &str) -> bool {
    matches!(
        kind,
        JOB_RSS_SYNC | JOB_COMPLETED_DOWNLOAD_HANDLING | JOB_MISSING_UPGRADE_SWEEP
    )
}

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
            if let Some(tag) = job.payload.get("arr_scope").and_then(Value::as_str) {
                return tag == "radarr";
            }
            false
        }
        ArrScope::Sonarr => {
            if let Some(tag) = job.payload.get("arr_scope").and_then(Value::as_str) {
                return tag == "sonarr";
            }
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Persistent Commands (`/command`, `/command/{id}`) backed by `JobEngine`
// ---------------------------------------------------------------------------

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

async fn resolve_scoped_episode_search_targets(
    runtime: &AppRuntime,
    scope: ArrScope,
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
    let Ok(tmdb) = runtime.settings.tmdb_client().await else {
        return;
    };
    let res = tokio::time::timeout(
        StdDuration::from_secs(METADATA_REFRESH_TIMEOUT_SECS),
        runtime.catalog.refresh_metadata_with_tmdb_and_quality(
            media_item_id,
            &tmdb,
            None,
            Some(&runtime.quality),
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

pub async fn run_command(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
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

    // Build a sanitized base payload so callers cannot smuggle internal JobEngine control fields
    // (such as `version_target_id`, `media_item_id`, or cross-scope `library_id`) to escape scope.
    let mut base_payload = Map::new();
    for key in ALLOWED_ARR_COMMAND_FIELDS {
        if let Some(val) = body_obj.get(*key) {
            base_payload.insert((*key).to_string(), val.clone());
        }
    }
    base_payload.insert("arr_command".to_string(), json!(name));
    base_payload.insert("arr_scope".to_string(), json!(scope.scope_tag()));

    if let Some(lib_id) = scope.library_id() {
        if let Some(req_lib) = body_obj
            .get("libraryId")
            .or_else(|| body_obj.get("library_id"))
            .and_then(Value::as_i64)
            && req_lib != lib_id.as_i64()
        {
            return Err(ArrError::bad_request(
                "Requested libraryId does not match this library-scoped Arr endpoint",
            ));
        }
        base_payload.insert("library_id".to_string(), json!(lib_id.as_i64()));
    } else if let Some(req_lib) = body_obj
        .get("libraryId")
        .or_else(|| body_obj.get("library_id"))
        .and_then(Value::as_i64)
    {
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

    match name {
        "ClearBlocklist" => {
            let deleted = if scope == ArrScope::Unified && scoped_library_id.is_none() {
                runtime.acquisition.clear_blocklist().await?
            } else {
                let effective_scope = scoped_library_id
                    .map(|id| ArrScope::Library(LibraryId::new(id)))
                    .unwrap_or(scope);
                let scoped = load_scoped_blocklist_entries(&runtime, effective_scope).await?;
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
            return Ok((
                StatusCode::CREATED,
                Json(json!({
                    "id": 0,
                    "name": "ClearBlocklist",
                    "commandName": "Clear Blocklist",
                    "message": format!("Cleared {deleted} blocklist entries"),
                    "status": "completed",
                    "result": "successful",
                })),
            ));
        }
        "RenameFiles" | "RenameMovie" => {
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
            let mut seen = HashSet::with_capacity(target_ids.len());
            for tid in target_ids {
                if !seen.insert(tid) {
                    continue;
                }
                let (detail, _) = load_scoped_target_and_item(
                    &runtime,
                    scope,
                    VersionTargetId::new(tid),
                    is_movie,
                    label,
                )
                .await?;
                if let Some(req_lib) = scoped_library_id
                    && detail.summary.library_id.as_i64() != req_lib
                {
                    return Err(ArrError::not_found(format!("{label} {tid} not found")));
                }
                validated_ids.push(tid);
            }
            let first_tid = validated_ids[0];
            let enqueued = if validated_ids.len() == 1 {
                let mut payload = json!({
                    "target_id": first_tid,
                    "arr_command": name,
                    "arr_scope": scope.scope_tag(),
                });
                if let Some(lib_id) = scoped_library_id
                    && let Some(obj) = payload.as_object_mut()
                {
                    obj.insert("library_id".to_string(), json!(lib_id));
                }
                runtime
                    .jobs
                    .enqueue(EnqueueJobRequest {
                        kind: JOB_ORGANIZE_APPLY.to_string(),
                        queue_class: QueueClass::DiskIo,
                        dedup_key: Some(marquee_core::jobs::organize_apply_dedup_key(
                            VersionTargetId::new(first_tid),
                        )),
                        priority: 5,
                        payload,
                        max_attempts: 1,
                        created_by_user_id: Some(principal.user_id),
                    })
                    .await?
            } else {
                let mut payload = json!({
                    "target_ids": validated_ids,
                    "arr_command": name,
                    "arr_scope": scope.scope_tag(),
                });
                if let Some(lib_id) = scoped_library_id
                    && let Some(obj) = payload.as_object_mut()
                {
                    obj.insert("library_id".to_string(), json!(lib_id));
                }
                runtime
                    .jobs
                    .enqueue(EnqueueJobRequest {
                        kind: JOB_ORGANIZE_APPLY_BULK.to_string(),
                        queue_class: QueueClass::DiskIo,
                        dedup_key: None,
                        priority: 5,
                        payload,
                        max_attempts: 1,
                        created_by_user_id: Some(principal.user_id),
                    })
                    .await?
            };
            let job = runtime.jobs.get(enqueued.job_id).await?;
            return Ok((StatusCode::CREATED, Json(job_to_arr_command(&job))));
        }
        // Targeted searches -> JOB_TARGET_SEARCH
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
                    &runtime,
                    scope,
                    VersionTargetId::new(mid),
                    true,
                    "Movie",
                )
                .await?;
                validated.push(detail.summary);
            }
            let dedup_key = if validated.len() == 1 {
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
            };
            let enqueued = runtime
                .jobs
                .enqueue(EnqueueJobRequest {
                    kind: JOB_TARGET_SEARCH.to_string(),
                    queue_class: QueueClass::ExternalApi,
                    dedup_key,
                    priority: 5,
                    payload: Value::Object(base_payload),
                    max_attempts: 1,
                    created_by_user_id: Some(principal.user_id),
                })
                .await?;
            let job = runtime.jobs.get(enqueued.job_id).await?;
            return Ok((StatusCode::CREATED, Json(job_to_arr_command(&job))));
        }

        "SeriesSearch" => {
            let sid = body_obj
                .get("seriesId")
                .and_then(Value::as_i64)
                .filter(|v| *v > 0)
                .ok_or_else(|| ArrError::bad_request("SeriesSearch requires 'seriesId'"))?;
            let (detail, _) = load_scoped_target_and_item(
                &runtime,
                scope,
                VersionTargetId::new(sid),
                false,
                "Series",
            )
            .await?;
            base_payload.insert("version_target_id".to_string(), json!(sid));
            base_payload.insert(
                "library_id".to_string(),
                json!(detail.summary.library_id.as_i64()),
            );
            let enqueued = runtime
                .jobs
                .enqueue(EnqueueJobRequest {
                    kind: JOB_TARGET_SEARCH.to_string(),
                    queue_class: QueueClass::ExternalApi,
                    dedup_key: Some(target_search_dedup_key(sid)),
                    priority: 5,
                    payload: Value::Object(base_payload),
                    max_attempts: 1,
                    created_by_user_id: Some(principal.user_id),
                })
                .await?;
            let job = runtime.jobs.get(enqueued.job_id).await?;
            return Ok((StatusCode::CREATED, Json(job_to_arr_command(&job))));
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
                &runtime,
                scope,
                VersionTargetId::new(sid),
                false,
                "Series",
            )
            .await?;
            base_payload.insert("version_target_id".to_string(), json!(sid));
            base_payload.insert("season".to_string(), json!(season_num));
            base_payload.insert(
                "library_id".to_string(),
                json!(detail.summary.library_id.as_i64()),
            );
            let enqueued = runtime
                .jobs
                .enqueue(EnqueueJobRequest {
                    kind: JOB_TARGET_SEARCH.to_string(),
                    queue_class: QueueClass::ExternalApi,
                    dedup_key: Some(format!("target_search:{sid}:s{season_num}")),
                    priority: 5,
                    payload: Value::Object(base_payload),
                    max_attempts: 1,
                    created_by_user_id: Some(principal.user_id),
                })
                .await?;
            let job = runtime.jobs.get(enqueued.job_id).await?;
            return Ok((StatusCode::CREATED, Json(job_to_arr_command(&job))));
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
            let mapped =
                resolve_scoped_episode_search_targets(&runtime, scope, req_series_id, &ep_ids)
                    .await?;
            let dedup_key = if mapped.len() == 1 {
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
            };
            let enqueued = runtime
                .jobs
                .enqueue(EnqueueJobRequest {
                    kind: JOB_TARGET_SEARCH.to_string(),
                    queue_class: QueueClass::ExternalApi,
                    dedup_key,
                    priority: 5,
                    payload: Value::Object(base_payload),
                    max_attempts: 1,
                    created_by_user_id: Some(principal.user_id),
                })
                .await?;
            let job = runtime.jobs.get(enqueued.job_id).await?;
            return Ok((StatusCode::CREATED, Json(job_to_arr_command(&job))));
        }

        // Scoped missing / cutoff sweeps -> JOB_MISSING_UPGRADE_SWEEP
        "MissingMoviesSearch"
        | "CutoffUnmetMoviesSearch"
        | "MissingEpisodeSearch"
        | "CutoffUnmetEpisodeSearch" => {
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
            let enqueued = runtime
                .jobs
                .enqueue(EnqueueJobRequest {
                    kind: JOB_MISSING_UPGRADE_SWEEP.to_string(),
                    queue_class: QueueClass::ExternalApi,
                    dedup_key,
                    priority: 5,
                    payload: Value::Object(base_payload),
                    max_attempts: 1,
                    created_by_user_id: Some(principal.user_id),
                })
                .await?;
            let job = runtime.jobs.get(enqueued.job_id).await?;
            return Ok((StatusCode::CREATED, Json(job_to_arr_command(&job))));
        }

        // Item/target-scoped refresh & rescan (with fallback to scoped library rescan when no ID)
        "RefreshMovie" | "RescanMovie" => {
            let movie_ids = collect_body_i64_ids(body_obj, "movieId", "movieIds");
            if !movie_ids.is_empty() {
                if movie_ids.len() > MAX_COMMAND_TARGET_IDS {
                    return Err(ArrError::bad_request(format!(
                        "movieIds cannot exceed {MAX_COMMAND_TARGET_IDS} entries"
                    )));
                }
                let mut validated = Vec::with_capacity(movie_ids.len());
                for mid in movie_ids {
                    let pair = load_scoped_target_and_item(
                        &runtime,
                        scope,
                        VersionTargetId::new(mid),
                        true,
                        "Movie",
                    )
                    .await?;
                    validated.push(pair);
                }
                if name == "RefreshMovie" {
                    let mut refreshed_items = HashSet::new();
                    for (_, item) in &validated {
                        if refreshed_items.insert(item.id) {
                            try_refresh_item_metadata_bounded(&runtime, item.id).await;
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
                return Ok((StatusCode::CREATED, Json(job_to_arr_command(&job))));
            }
        }

        "RefreshSeries" | "RescanSeries" => {
            if let Some(sid) = body_obj
                .get("seriesId")
                .and_then(Value::as_i64)
                .filter(|v| *v > 0)
            {
                let (detail, item) = load_scoped_target_and_item(
                    &runtime,
                    scope,
                    VersionTargetId::new(sid),
                    false,
                    "Series",
                )
                .await?;
                if name == "RefreshSeries" {
                    try_refresh_item_metadata_bounded(&runtime, item.id).await;
                }
                base_payload.insert("version_target_id".to_string(), json!(sid));
                base_payload.insert(
                    "library_id".to_string(),
                    json!(detail.summary.library_id.as_i64()),
                );
                let enqueued = runtime
                    .jobs
                    .enqueue(EnqueueJobRequest {
                        kind: JOB_LIBRARY_RESCAN.to_string(),
                        queue_class: QueueClass::DiskIo,
                        dedup_key: Some(format!("scan:target:{sid}")),
                        priority: 5,
                        payload: Value::Object(base_payload),
                        max_attempts: 1,
                        created_by_user_id: Some(principal.user_id),
                    })
                    .await?;
                let job = runtime.jobs.get(enqueued.job_id).await?;
                return Ok((StatusCode::CREATED, Json(job_to_arr_command(&job))));
            }
        }

        _ => {}
    }

    // Remaining system / scoped-library commands
    let (job_kind, queue_class) = match name {
        "RefreshMovie" | "RescanMovie" | "RefreshSeries" | "RescanSeries" | "RescanFolders" => {
            (JOB_LIBRARY_RESCAN, QueueClass::DiskIo)
        }
        "DownloadedMoviesScan" | "DownloadedEpisodesScan" | "RefreshMonitoredDownloads" => {
            (JOB_COMPLETED_DOWNLOAD_HANDLING, QueueClass::DiskIo)
        }
        "RssSync" => (JOB_RSS_SYNC, QueueClass::ExternalApi),
        "Backup" => (JOB_CONFIG_BACKUP, QueueClass::DiskIo),
        _ => {
            return Err(ArrError::bad_request(format!(
                "Unsupported Arr v3 command '{name}'"
            )));
        }
    };

    let dedup_key = match job_kind {
        JOB_COMPLETED_DOWNLOAD_HANDLING => Some(DEDUP_CDH.to_string()),
        JOB_RSS_SYNC => Some(DEDUP_RSS_SYNC.to_string()),
        JOB_CONFIG_BACKUP => Some(DEDUP_CONFIG_BACKUP.to_string()),
        JOB_LIBRARY_RESCAN => Some(
            scoped_library_id
                .map(library_scan_dedup_key)
                .unwrap_or_else(|| DEDUP_LIBRARY_SCAN_ALL.to_string()),
        ),
        _ => None,
    };

    let enqueued = runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: job_kind.to_string(),
            queue_class,
            dedup_key,
            priority: 5,
            payload: Value::Object(base_payload),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;

    let job = runtime.jobs.get(enqueued.job_id).await?;
    Ok((StatusCode::CREATED, Json(job_to_arr_command(&job))))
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

// ---------------------------------------------------------------------------
// Queue (`/queue`, `/queue/{id}`, `/queue/bulk`, `/queue/details`, `/queue/status`)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArrQueueBulkDeleteBody {
    #[serde(default)]
    pub ids: Vec<i64>,
}

fn synthetic_queue_id(client_id: &str, external_id: &str) -> i64 {
    // Deterministic non-zero FNV-1a hash in [1_000_000_000, 1_999_999_999] so it never
    // collides with small DB tracked_download IDs or emits 0.
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in client_id
        .as_bytes()
        .iter()
        .chain([&b':'])
        .chain(external_id.as_bytes())
    {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    1_000_000_000 + (hash % 1_000_000_000) as i64
}

fn format_timeleft(eta_seconds: Option<i64>) -> Option<String> {
    let secs = eta_seconds.filter(|&s| s >= 0)?;
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let hours = rem / 3600;
    let mins = (rem % 3600) / 60;
    let s = rem % 60;
    if days > 0 {
        Some(format!("{days}.{hours:02}:{mins:02}:{s:02}"))
    } else {
        Some(format!("{hours:02}:{mins:02}:{s:02}"))
    }
}

fn tracked_download_status_and_state(
    entry: &marquee_core::QueueEntryView,
) -> (&'static str, &'static str) {
    if let Some(td) = entry.tracked_download.as_ref() {
        let status = match td.state {
            DownloadState::NeedsManualImport => "warning",
            DownloadState::Failed => "error",
            _ => "ok",
        };
        let state = match td.state {
            DownloadState::Submitting | DownloadState::Queued | DownloadState::Downloading => {
                "downloading"
            }
            DownloadState::Relocating => "importPending",
            DownloadState::Importing => "importing",
            DownloadState::NeedsManualImport => "importBlocked",
            DownloadState::ImportedSeeding | DownloadState::Imported => "imported",
            DownloadState::Failed => "failed",
            DownloadState::Removed => "ignored",
        };
        (status, state)
    } else {
        let status = if entry.item.status.eq_ignore_ascii_case("failed") {
            "error"
        } else if entry.item.is_stalled || entry.item.is_metadata_stalled {
            "warning"
        } else {
            "ok"
        };
        let state = if entry.item.status.eq_ignore_ascii_case("failed") {
            "failed"
        } else if entry.item.status.eq_ignore_ascii_case("completed")
            || entry.item.status.eq_ignore_ascii_case("seeding")
        {
            "importPending"
        } else {
            "downloading"
        };
        (status, state)
    }
}

async fn load_target_scope_map_for_ids(
    runtime: &AppRuntime,
    target_ids: impl IntoIterator<Item = VersionTargetId>,
) -> Result<HashMap<i64, (LibraryId, MediaType)>, ArrError> {
    let unique_ids: HashSet<VersionTargetId> = target_ids.into_iter().collect();
    if unique_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let libs = runtime.libraries.list().await?;
    let lib_media_types: HashMap<LibraryId, MediaType> =
        libs.into_iter().map(|l| (l.id, l.media_type)).collect();

    let mut out = HashMap::with_capacity(unique_ids.len());
    for tid in unique_ids {
        match runtime.targets.get_target(tid).await {
            Ok(detail) => {
                if let Some(&mt) = lib_media_types.get(&detail.summary.library_id) {
                    out.insert(tid.as_i64(), (detail.summary.library_id, mt));
                }
            }
            Err(CoreError::NotFound(_)) => continue,
            Err(err) => return Err(err.into()),
        }
    }
    Ok(out)
}

async fn load_target_scope_map_for_queue(
    runtime: &AppRuntime,
    entries: &[marquee_core::QueueEntryView],
) -> Result<HashMap<i64, (LibraryId, MediaType)>, ArrError> {
    let target_ids = entries
        .iter()
        .filter_map(|e| e.tracked_download.as_ref().and_then(|t| t.version_target_id));
    load_target_scope_map_for_ids(runtime, target_ids).await
}

fn filter_queue_for_scope<'a>(
    entries: &'a [marquee_core::QueueEntryView],
    target_map: &HashMap<i64, (LibraryId, MediaType)>,
    scope: ArrScope,
    include_unknown: bool,
) -> Vec<(&'a marquee_core::QueueEntryView, Option<MediaType>)> {
    let mut out = Vec::new();
    for entry in entries {
        let target_info = entry
            .tracked_download
            .as_ref()
            .and_then(|t| t.version_target_id)
            .and_then(|tid| target_map.get(&tid.as_i64()).copied());
        match (scope, target_info) {
            (_, Some((lib_id, mt))) if scope.allows_library(lib_id, mt) => {
                out.push((entry, Some(mt)));
            }
            (ArrScope::Unified | ArrScope::Radarr | ArrScope::Sonarr, None) if include_unknown => {
                out.push((entry, None));
            }
            _ => {}
        }
    }
    out
}

#[derive(Debug, Clone, Copy, Default)]
struct EmbedOptions {
    include_movie: bool,
    include_series: bool,
    include_episode: bool,
    include_episode_file: bool,
}

impl EmbedOptions {
    fn from_query(q: &ArrQuery) -> Self {
        Self {
            include_movie: q.get_bool("includeMovie").unwrap_or(false),
            include_series: q.get_bool("includeSeries").unwrap_or(false),
            include_episode: q.get_bool("includeEpisode").unwrap_or(false),
            include_episode_file: q.get_bool("includeEpisodeFile").unwrap_or(false),
        }
    }

    fn any(self) -> bool {
        self.include_movie || self.include_series || self.include_episode
    }
}

fn flatten_arr_history_data(details: Value) -> Value {
    let mut out = Map::new();
    if let Value::Object(map) = details {
        for (k, v) in map {
            let s = match v {
                Value::Null => continue,
                Value::String(s) => s,
                Value::Bool(b) => b.to_string(),
                Value::Number(n) => n.to_string(),
                other => other.to_string(),
            };
            out.insert(k, Value::String(s));
        }
    }
    Value::Object(out)
}

fn queue_entry_to_arr(
    entry: &marquee_core::QueueEntryView,
    media_type: Option<MediaType>,
    embed: EmbedOptions,
    detail_map: &HashMap<i64, (marquee_core::VersionTargetDetail, marquee_core::MediaItemDetail)>,
    rf_map: &HashMap<i64, String>,
) -> Value {
    let td = entry.tracked_download.as_ref();
    let total = entry.item.size_bytes;
    let remaining = entry.item.remaining_bytes;
    let target_id = td.and_then(|t| t.version_target_id).map(|v| v.as_i64());
    let (movie_id, series_id) = match media_type {
        Some(MediaType::Movie) => (target_id, None),
        Some(MediaType::Series | MediaType::Anime) => (None, target_id),
        None => (None, None),
    };
    let episode_id = td.and_then(|t| t.episode_ids.first()).map(|e| e.as_i64());
    let (tracked_status, tracked_state) = tracked_download_status_and_state(entry);
    let id = td
        .map(|t| t.id.as_i64())
        .filter(|&v| v > 0)
        .unwrap_or_else(|| synthetic_queue_id(&entry.item.client_id, &entry.item.external_id));
    let timeleft = format_timeleft(entry.item.eta_seconds);
    let est_completion = entry
        .item
        .eta_seconds
        .filter(|&s| (0..8_640_000).contains(&s))
        .and_then(|s| Duration::try_seconds(s).and_then(|d| Utc::now().checked_add_signed(d)));

    let mut obj = json!({
        "id": id,
        "title": entry.item.title,
        "size": total,
        "sizeleft": remaining,
        "timeleft": timeleft,
        "status": entry.item.status,
        "trackedDownloadStatus": tracked_status,
        "trackedDownloadState": tracked_state,
        "statusMessages": td.and_then(|t| t.status_message.clone()).map(|m| vec![json!({ "title": m, "messages": [m] })]).unwrap_or_default(),
        "errorMessage": entry.item.error_message.clone().unwrap_or_default(),
        "downloadId": entry.item.external_id,
        "protocol": entry.item.protocol.as_str(),
        "downloadClient": entry.item.client_name,
        "indexer": td.and_then(|t| t.indexer_name.clone()).unwrap_or_default(),
        "outputPath": entry.item.mapped_output_path.clone().or_else(|| entry.item.remote_output_path.clone()).unwrap_or_default(),
        "quality": arr_quality_payload(td.and_then(|t| t.quality.as_deref())),
        "customFormats": [],
        "customFormatScore": td.and_then(|t| t.custom_format_score).unwrap_or(0),
        "languages": [{ "id": 1, "name": "English" }],
    });
    if let Some(map) = obj.as_object_mut() {
        if let Some(mid) = movie_id {
            map.insert("movieId".to_string(), json!(mid));
        }
        if let Some(sid) = series_id {
            map.insert("seriesId".to_string(), json!(sid));
        }
        if let Some(eid) = episode_id {
            map.insert("episodeId".to_string(), json!(eid));
        }
        if let Some(est) = est_completion {
            map.insert("estimatedCompletionTime".to_string(), json!(est));
        }
        if let Some(added) = td.map(|t| t.grabbed_at) {
            map.insert("added".to_string(), json!(added));
        }
        if let Some(tid) = target_id
            && let Some((detail, item)) = detail_map.get(&tid)
        {
            if movie_id.is_some() && embed.include_movie {
                map.insert("movie".to_string(), movie_to_arr_json(detail, item, rf_map));
            }
            if series_id.is_some() && embed.include_series {
                map.insert("series".to_string(), series_to_arr_json(detail, item, rf_map));
            }
            if series_id.is_some()
                && embed.include_episode
                && let Some(eid) = episode_id
                && let Some(ep) =
                    format_single_episode_arr(detail, item, eid, embed.include_episode_file, Some(rf_map))
            {
                map.insert("episode".to_string(), ep);
            }
        }
    }
    obj
}

pub async fn list_queue(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("queue.view")?;
    let include_unknown = q.get_bool("includeUnknownMovieItems").unwrap_or(false)
        || q.get_bool("includeUnknownSeriesItems").unwrap_or(false);
    let movie_ids = q.get_i64_set("movieIds");
    let series_ids = q.get_i64_set("seriesIds");
    let episode_ids = q.get_i64_set("episodeIds");
    let protocol_filter: Vec<String> = q
        .get_strings("protocol")
        .into_iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();

    let all = runtime.acquisition.list_queue().await?;
    let target_map = load_target_scope_map_for_queue(&runtime, &all).await?;
    let mut scoped = filter_queue_for_scope(&all, &target_map, scope, include_unknown);

    scoped.retain(|(entry, mt)| {
        let tid = entry
            .tracked_download
            .as_ref()
            .and_then(|t| t.version_target_id)
            .map(|v| v.as_i64());
        if let Some(ref allow) = movie_ids
            && !(*mt == Some(MediaType::Movie) && tid.is_some_and(|id| allow.contains(&id)))
        {
            return false;
        }
        if let Some(ref allow) = series_ids
            && !(matches!(mt, Some(MediaType::Series | MediaType::Anime))
                && tid.is_some_and(|id| allow.contains(&id)))
        {
            return false;
        }
        if let Some(ref allow) = episode_ids {
            let matches_ep = entry
                .tracked_download
                .as_ref()
                .is_some_and(|t| t.episode_ids.iter().any(|e| allow.contains(&e.as_i64())));
            if !matches_ep {
                return false;
            }
        }
        protocol_filter.is_empty()
            || protocol_filter.contains(&entry.item.protocol.as_str().to_ascii_lowercase())
    });

    let embed = EmbedOptions::from_query(&q);
    let total = scoped.len() as u64;
    let page = q.page().unwrap_or(1).max(1);
    let page_size = q.page_size().unwrap_or(20).clamp(1, 200);
    let offset = usize::try_from((page - 1).saturating_mul(page_size)).unwrap_or(usize::MAX);
    let page_slice: Vec<(&marquee_core::QueueEntryView, Option<MediaType>)> = scoped
        .into_iter()
        .skip(offset)
        .take(page_size as usize)
        .collect();
    let (detail_map, rf_map) = if embed.any() {
        let tids = page_slice
            .iter()
            .filter_map(|(e, _)| e.tracked_download.as_ref().and_then(|t| t.version_target_id));
        load_target_detail_and_item_map(&runtime, tids).await?
    } else {
        (HashMap::new(), HashMap::new())
    };
    let records: Vec<Value> = page_slice
        .into_iter()
        .map(|(entry, mt)| queue_entry_to_arr(entry, mt, embed, &detail_map, &rf_map))
        .collect();
    Ok(Json(json!({
        "page": page,
        "pageSize": page_size,
        "sortKey": q.sort_key().unwrap_or_else(|| "timeleft".to_string()),
        "sortDirection": q.sort_direction().unwrap_or_else(|| "ascending".to_string()),
        "totalRecords": total,
        "records": records,
    })))
}

pub async fn delete_queue_item(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
    q: ArrQuery,
) -> Result<StatusCode, ArrError> {
    principal.require_permission("queue.manage")?;
    let remove_from_client = q.get_bool("removeFromClient").unwrap_or(true);
    let blocklist = q.get_bool("blocklist").unwrap_or(false);
    let all = runtime.acquisition.list_queue().await?;
    let target_map = load_target_scope_map_for_queue(&runtime, &all).await?;
    let scoped = filter_queue_for_scope(&all, &target_map, scope, false);
    let (entry, _) = scoped
        .into_iter()
        .find(|(e, _)| {
            e.tracked_download
                .as_ref()
                .is_some_and(|td| td.id.as_i64() == id)
        })
        .ok_or_else(|| ArrError::not_found(format!("Queue item {id} not found")))?;
    let td = entry
        .tracked_download
        .as_ref()
        .ok_or_else(|| ArrError::not_found(format!("Queue item {id} not found")))?;
    runtime
        .acquisition
        .remove_queue_item_with_client_control(
            td.client_id,
            &entry.item.external_id,
            remove_from_client,
            remove_from_client,
            blocklist,
        )
        .await?;
    Ok(StatusCode::OK)
}

pub async fn delete_queue_bulk(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
    Json(body): Json<ArrQueueBulkDeleteBody>,
) -> Result<StatusCode, ArrError> {
    principal.require_permission("queue.manage")?;
    let remove_from_client = q.get_bool("removeFromClient").unwrap_or(true);
    let blocklist = q.get_bool("blocklist").unwrap_or(false);
    if body.ids.len() > 200 {
        return Err(ArrError::bad_request("ids cannot exceed 200 entries"));
    }
    let all = runtime.acquisition.list_queue().await?;
    let target_map = load_target_scope_map_for_queue(&runtime, &all).await?;
    let scoped = filter_queue_for_scope(&all, &target_map, scope, false);
    let mut seen_ids = HashSet::with_capacity(body.ids.len());
    for id in body.ids {
        if !seen_ids.insert(id) {
            continue;
        }
        if let Some((entry, _)) = scoped.iter().find(|(e, _)| {
            e.tracked_download
                .as_ref()
                .is_some_and(|td| td.id.as_i64() == id)
        }) && let Some(td) = entry.tracked_download.as_ref()
        {
            runtime
                .acquisition
                .remove_queue_item_with_client_control(
                    td.client_id,
                    &entry.item.external_id,
                    remove_from_client,
                    remove_from_client,
                    blocklist,
                )
                .await?;
        }
    }
    Ok(StatusCode::OK)
}

pub async fn queue_details(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("queue.view")?;
    let movie_id = q.get_i64("movieId");
    let series_id = q.get_i64("seriesId");
    let episode_ids = q.get_i64_set("episodeIds");

    let all = runtime.acquisition.list_queue().await?;
    let target_map = load_target_scope_map_for_queue(&runtime, &all).await?;
    let mut scoped = filter_queue_for_scope(&all, &target_map, scope, false);
    scoped.retain(|(entry, mt)| {
        let tid = entry
            .tracked_download
            .as_ref()
            .and_then(|t| t.version_target_id)
            .map(|v| v.as_i64());
        if let Some(mid) = movie_id
            && !(*mt == Some(MediaType::Movie) && tid == Some(mid))
        {
            return false;
        }
        if let Some(sid) = series_id
            && !(matches!(mt, Some(MediaType::Series | MediaType::Anime)) && tid == Some(sid))
        {
            return false;
        }
        if let Some(ref allow) = episode_ids {
            let matches_ep = entry
                .tracked_download
                .as_ref()
                .is_some_and(|t| t.episode_ids.iter().any(|e| allow.contains(&e.as_i64())));
            if !matches_ep {
                return false;
            }
        }
        true
    });
    let embed = EmbedOptions::from_query(&q);
    let (detail_map, rf_map) = if embed.any() {
        let tids = scoped
            .iter()
            .filter_map(|(e, _)| e.tracked_download.as_ref().and_then(|t| t.version_target_id));
        load_target_detail_and_item_map(&runtime, tids).await?
    } else {
        (HashMap::new(), HashMap::new())
    };
    Ok(Json(Value::Array(
        scoped
            .into_iter()
            .map(|(entry, mt)| queue_entry_to_arr(entry, mt, embed, &detail_map, &rf_map))
            .collect(),
    )))
}

pub async fn queue_status(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("queue.view")?;
    let all = runtime.acquisition.list_queue().await?;
    let target_map = load_target_scope_map_for_queue(&runtime, &all).await?;
    let scoped = filter_queue_for_scope(&all, &target_map, scope, false);
    let total = scoped.len();
    let mut errors = 0usize;
    let mut warnings = 0usize;
    for (entry, _) in &scoped {
        match tracked_download_status_and_state(entry).0 {
            "error" => errors += 1,
            "warning" => warnings += 1,
            _ => {}
        }
    }
    let unknown_entries: Vec<&marquee_core::QueueEntryView> = all
        .iter()
        .filter(|e| {
            e.tracked_download
                .as_ref()
                .and_then(|t| t.version_target_id)
                .is_none()
        })
        .collect();
    let unknown_count = if matches!(scope, ArrScope::Library(_)) {
        0
    } else {
        unknown_entries.len()
    };
    let unknown_errors = unknown_count > 0
        && unknown_entries
            .iter()
            .any(|e| tracked_download_status_and_state(e).0 == "error");
    let unknown_warnings = unknown_count > 0
        && unknown_entries
            .iter()
            .any(|e| tracked_download_status_and_state(e).0 == "warning");

    Ok(Json(json!({
        "totalCount": total,
        "count": total,
        "unknownCount": unknown_count,
        "errors": errors > 0,
        "warnings": warnings > 0,
        "unknownErrors": unknown_errors,
        "unknownWarnings": unknown_warnings,
    })))
}

// ---------------------------------------------------------------------------
// Blocklist (`/blocklist`, `/blocklist/{id}`, `/blocklist/bulk`)
// ---------------------------------------------------------------------------

async fn load_scoped_blocklist_entries(
    runtime: &AppRuntime,
    scope: ArrScope,
) -> Result<Vec<(BlocklistEntryView, Option<i64>, Option<MediaType>)>, ArrError> {
    let libs = runtime.libraries.list().await?;
    let lib_media_types: HashMap<LibraryId, MediaType> =
        libs.into_iter().map(|l| (l.id, l.media_type)).collect();

    let mut all_entries = Vec::new();
    for page_num in 1..=MAX_BLOCKLIST_SCAN_PAGES {
        let page = runtime
            .acquisition
            .list_blocklist(
                None,
                PageRequest {
                    page: Some(page_num),
                    page_size: Some(200),
                },
            )
            .await?;
        all_entries.extend(page.items);
        if !page.has_more {
            break;
        }
    }

    let mut item_target_cache: HashMap<MediaItemId, Option<(i64, MediaType)>> = HashMap::new();
    let mut out = Vec::new();

    for entry in all_entries {
        if let Some(mid) = entry.media_item_id {
            let resolved = if let Some(cached) = item_target_cache.get(&mid) {
                *cached
            } else {
                let summaries = list_targets_with_filter(
                    runtime,
                    TargetListFilter {
                        library_id: scope.library_id(),
                        media_item_id: Some(mid),
                        ..Default::default()
                    },
                )
                .await?;
                let matched = summaries.into_iter().find_map(|s| {
                    let mt = lib_media_types.get(&s.library_id).copied()?;
                    scope
                        .allows_library(s.library_id, mt)
                        .then_some((s.id.as_i64(), mt))
                });
                item_target_cache.insert(mid, matched);
                matched
            };
            match resolved {
                Some((tid, mt)) => out.push((entry, Some(tid), Some(mt))),
                None if scope == ArrScope::Unified => out.push((entry, None, None)),
                None => {}
            }
        } else if scope == ArrScope::Unified {
            out.push((entry, None, None));
        }
    }
    Ok(out)
}

fn blocklist_entry_to_arr(
    entry: &BlocklistEntryView,
    target_id: Option<i64>,
    media_type: Option<MediaType>,
) -> Value {
    let (movie_id, series_id) = match media_type {
        Some(MediaType::Movie) => (target_id, None),
        Some(MediaType::Series | MediaType::Anime) => (None, target_id),
        None => (None, None),
    };
    json!({
        "id": entry.id.as_i64(),
        "movieId": movie_id,
        "seriesId": series_id,
        "episodeIds": [],
        "sourceTitle": entry.release_title,
        "languages": [{ "id": 1, "name": "English" }],
        "quality": arr_quality_payload(None),
        "customFormats": [],
        "date": entry.created_at,
        "protocol": entry.protocol.as_str(),
        "indexer": entry.indexer_name.clone().unwrap_or_default(),
        "message": entry.reason,
        "downloadId": entry.download_id,
    })
}

pub async fn list_blocklist(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("queue.view")?;
    let proto_filters: HashSet<DownloadProtocol> = q
        .get_strings("protocols")
        .into_iter()
        .chain(q.get_strings("protocol"))
        .filter_map(|p| match p.to_ascii_lowercase().as_str() {
            "1" | "usenet" => Some(DownloadProtocol::Usenet),
            "2" | "torrent" => Some(DownloadProtocol::Torrent),
            _ => None,
        })
        .collect();

    let mut scoped = load_scoped_blocklist_entries(&runtime, scope).await?;
    if !proto_filters.is_empty() {
        scoped.retain(|(e, _, _)| proto_filters.contains(&e.protocol));
    }
    let total = scoped.len() as u64;
    let page = q.page().unwrap_or(1).max(1);
    let page_size = q.page_size().unwrap_or(20).clamp(1, 200);
    let offset = usize::try_from((page - 1).saturating_mul(page_size)).unwrap_or(usize::MAX);
    let records: Vec<Value> = scoped
        .into_iter()
        .skip(offset)
        .take(page_size as usize)
        .map(|(entry, tid, mt)| blocklist_entry_to_arr(&entry, tid, mt))
        .collect();
    Ok(Json(json!({
        "page": page,
        "pageSize": page_size,
        "sortKey": q.sort_key().unwrap_or_else(|| "date".to_string()),
        "sortDirection": q.sort_direction().unwrap_or_else(|| "descending".to_string()),
        "totalRecords": total,
        "records": records,
    })))
}

pub async fn delete_blocklist_item(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    principal.require_permission("queue.manage")?;
    let scoped = load_scoped_blocklist_entries(&runtime, scope).await?;
    let found = scoped.iter().any(|(e, _, _)| e.id.as_i64() == id);
    if !found {
        return Err(ArrError::not_found(format!("Blocklist item {id} not found")));
    }
    runtime
        .acquisition
        .delete_blocklist_entry(BlocklistId::new(id))
        .await?;
    Ok(StatusCode::OK)
}

pub async fn delete_blocklist_bulk(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Json(body): Json<ArrQueueBulkDeleteBody>,
) -> Result<StatusCode, ArrError> {
    principal.require_permission("queue.manage")?;
    if body.ids.len() > 200 {
        return Err(ArrError::bad_request("ids cannot exceed 200 entries"));
    }
    let scoped = load_scoped_blocklist_entries(&runtime, scope).await?;
    let visible_ids: HashSet<i64> = scoped.iter().map(|(e, _, _)| e.id.as_i64()).collect();
    let mut seen = HashSet::with_capacity(body.ids.len());
    for id in body.ids {
        if seen.insert(id) && visible_ids.contains(&id) {
            runtime
                .acquisition
                .delete_blocklist_entry(BlocklistId::new(id))
                .await?;
        }
    }
    Ok(StatusCode::OK)
}

// ---------------------------------------------------------------------------
// Interactive Release Search & Grab (`/release`)
// ---------------------------------------------------------------------------

fn evaluated_release_to_arr(r: &EvaluatedReleaseView, target_id: i64, is_movie: bool) -> Value {
    let flags_mask: i64 = r
        .flags
        .iter()
        .filter_map(|f| indexer_flag_name_to_id(f))
        .fold(0, |acc, bit| acc | bit);
    let age_hours = r.age_hours.unwrap_or(0.0);
    json!({
        "guid": r.guid,
        "quality": arr_quality_payload(Some(&r.quality)),
        "customFormats": r.matched_formats.iter().map(|f| json!({ "id": f.id, "name": f.name })).collect::<Vec<_>>(),
        "customFormatScore": r.custom_format_score,
        "qualityWeight": r.quality_rank.unwrap_or(0),
        "age": (age_hours / 24.0).floor().max(0.0) as i64,
        "ageHours": age_hours,
        "ageMinutes": age_hours * 60.0,
        "size": r.size_bytes.unwrap_or(0),
        "indexerId": r.indexer_id.as_i64(),
        "indexer": r.indexer_name,
        "title": r.title,
        "fullSeason": r.is_season_pack,
        "approved": r.accepted,
        "rejected": !r.accepted,
        "rejections": r.rejection_reasons,
        "publishDate": r.published_at,
        "downloadUrl": r.download_url_redacted,
        "infoUrl": r.info_url,
        "protocol": r.protocol.as_str(),
        "seeders": r.seeders,
        "leechers": r.leechers,
        "indexerFlags": flags_mask,
        "movieId": if is_movie { Some(target_id) } else { None },
        "seriesId": if !is_movie { Some(target_id) } else { None },
        "episodeIds": r.matched_episode_ids.iter().map(|e| e.as_i64()).collect::<Vec<_>>(),
    })
}

pub async fn list_releases(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("queue.view")?;
    let (target_id, is_movie, season, episode) = if let Some(mid) = q.get_i64("movieId") {
        let (detail, _) =
            load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(mid), true, "Movie")
                .await?;
        (detail.summary.id, true, None, None)
    } else if let Some(eid) = q.get_i64("episodeId") {
        let (detail, _, sn, en) =
            find_scoped_episode_target(&runtime, scope, EpisodeId::new(eid))
                .await?
                .ok_or_else(|| ArrError::not_found(format!("Episode {eid} not found")))?;
        (detail.summary.id, false, Some(sn), Some(en))
    } else if let Some(sid) = q.get_i64("seriesId") {
        let (detail, _) = load_scoped_target_and_item(
            &runtime,
            scope,
            VersionTargetId::new(sid),
            false,
            "Series",
        )
        .await?;
        (detail.summary.id, false, q.get_i32("seasonNumber"), None)
    } else {
        return Err(ArrError::bad_request(
            "GET /release requires movieId, episodeId, or seriesId",
        ));
    };

    let result = runtime
        .acquisition
        .search_target(target_id, season, episode, true)
        .await?;
    let out: Vec<Value> = result
        .releases
        .iter()
        .map(|r| evaluated_release_to_arr(r, target_id.as_i64(), is_movie))
        .collect();
    Ok(Json(Value::Array(out)))
}

pub async fn grab_release(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("queue.manage")?;

    let (target_id, is_movie, season, episode, explicit_ep_ids) = if let Some(mid) = body
        .get("movieId")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
    {
        let (detail, _) =
            load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(mid), true, "Movie")
                .await?;
        (detail.summary.id, true, None, None, Vec::new())
    } else if let Some(eid) = body
        .get("episodeId")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
    {
        let (detail, _, sn, en) =
            find_scoped_episode_target(&runtime, scope, EpisodeId::new(eid))
                .await?
                .ok_or_else(|| ArrError::not_found(format!("Episode {eid} not found")))?;
        (
            detail.summary.id,
            false,
            Some(sn),
            Some(en),
            vec![EpisodeId::new(eid)],
        )
    } else if let Some(sid) = body
        .get("seriesId")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
    {
        let (detail, _) = load_scoped_target_and_item(
            &runtime,
            scope,
            VersionTargetId::new(sid),
            false,
            "Series",
        )
        .await?;
        let sn = body
            .get("seasonNumber")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok());
        let ep_ids: Vec<EpisodeId> = body
            .get("episodeIds")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_i64)
                    .filter(|v| *v > 0)
                    .map(EpisodeId::new)
                    .collect()
            })
            .unwrap_or_default();
        (detail.summary.id, false, sn, None, ep_ids)
    } else {
        return Err(ArrError::bad_request(
            "POST /release requires movieId, episodeId, or seriesId",
        ));
    };

    let indexer_id = body
        .get("indexerId")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
        .map(IndexerId::new);

    let grab_req = if let (Some(download_url), Some(title)) = (
        body.get("downloadUrl")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        body.get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    ) {
        let protocol = match body
            .get("protocol")
            .and_then(Value::as_str)
            .unwrap_or("torrent")
            .to_ascii_lowercase()
            .as_str()
        {
            "usenet" => DownloadProtocol::Usenet,
            _ => DownloadProtocol::Torrent,
        };
        GrabReleaseRequest {
            version_target_id: target_id,
            episode_ids: explicit_ep_ids,
            release_title: title.to_string(),
            download_url: download_url.to_string(),
            protocol,
            indexer_id,
            indexer_name: body
                .get("indexer")
                .and_then(Value::as_str)
                .map(str::to_string),
            download_client_id: None,
            quality: body
                .get("quality")
                .and_then(|q| q.get("quality"))
                .and_then(|q| q.get("name"))
                .and_then(Value::as_str)
                .map(str::to_string),
            custom_format_score: body
                .get("customFormatScore")
                .and_then(Value::as_i64)
                .and_then(|v| i32::try_from(v).ok()),
            size_bytes: body.get("size").and_then(Value::as_i64),
            published_at: None,
            info_hash: body
                .get("infoHash")
                .and_then(Value::as_str)
                .map(str::to_string),
            is_season_pack: body
                .get("fullSeason")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            bypass_delay: true,
            fallback_triggered: false,
        }
    } else {
        let guid = body
            .get("guid")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ArrError::bad_request("POST /release requires 'guid' (or 'downloadUrl' + 'title')")
            })?;
        let search = runtime
            .acquisition
            .search_target(target_id, season, episode, true)
            .await?;
        let matched = search
            .releases
            .into_iter()
            .find(|r| r.guid == guid && indexer_id.is_none_or(|iid| r.indexer_id == iid))
            .ok_or_else(|| ArrError::not_found(format!("Release '{guid}' not found")))?;
        let ep_ids = if explicit_ep_ids.is_empty() {
            matched.matched_episode_ids
        } else {
            explicit_ep_ids
        };
        GrabReleaseRequest {
            version_target_id: target_id,
            episode_ids: ep_ids,
            release_title: matched.title,
            download_url: matched.download_url,
            protocol: matched.protocol,
            indexer_id: Some(matched.indexer_id),
            indexer_name: Some(matched.indexer_name),
            download_client_id: None,
            quality: Some(matched.quality),
            custom_format_score: Some(matched.custom_format_score),
            size_bytes: matched.size_bytes.and_then(|s| i64::try_from(s).ok()),
            published_at: matched.published_at,
            info_hash: matched.info_hash,
            is_season_pack: matched.is_season_pack,
            bypass_delay: true,
            fallback_triggered: false,
        }
    };

    let tracked = runtime.acquisition.grab_release(grab_req).await?;
    Ok(Json(json!({
        "guid": body.get("guid").and_then(Value::as_str).unwrap_or_default(),
        "title": tracked.release_title,
        "indexerId": tracked.indexer_id.map(|i| i.as_i64()).unwrap_or(0),
        "indexer": tracked.indexer_name.unwrap_or_default(),
        "protocol": tracked.protocol.as_str(),
        "approved": true,
        "rejected": false,
        "movieId": if is_movie { Some(target_id.as_i64()) } else { None },
        "seriesId": if !is_movie { Some(target_id.as_i64()) } else { None },
        "episodeIds": tracked.episode_ids.iter().map(|e| e.as_i64()).collect::<Vec<_>>(),
    })))
}

// ---------------------------------------------------------------------------
// Calendar (`/calendar`)
// ---------------------------------------------------------------------------

fn parse_arr_date(raw: Option<&str>, default: NaiveDate) -> NaiveDate {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return default;
    };
    let date_part = s.get(..10).unwrap_or(s);
    NaiveDate::parse_from_str(date_part, "%Y-%m-%d").unwrap_or(default)
}

pub async fn list_calendar(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("calendar.view")?;
    let today = Utc::now().date_naive();
    let start = parse_arr_date(q.get_str("start"), today);
    let end = parse_arr_date(q.get_str("end"), start + Duration::days(30));
    let unmonitored = q.get_bool("unmonitored").unwrap_or(false);
    let include_episode_file = q.get_bool("includeEpisodeFile").unwrap_or(false);
    if end < start {
        return Ok(Json(Value::Array(Vec::new())));
    }
    if (end - start).num_days() > MAX_CALENDAR_SPAN_DAYS {
        return Err(ArrError::bad_request(format!(
            "Calendar date range cannot exceed {MAX_CALENDAR_SPAN_DAYS} days"
        )));
    }

    let entries: Vec<_> = runtime
        .read_models
        .calendar(start, end, unmonitored)
        .await?
        .into_iter()
        .filter(|e| scope.allows_library(e.library_id, e.media_type))
        .collect();

    let (detail_map, rf_map) = load_target_detail_and_item_map(
        &runtime,
        entries.iter().map(|e| e.version_target_id),
    )
    .await?;

    let out: Vec<Value> = entries
        .into_iter()
        .map(|e| {
            let utc_date = format_arr_utc_datetime(Some(&e.date))
                .unwrap_or_else(|| format!("{}T00:00:00Z", e.date));
            let tid = e.version_target_id.as_i64();
            if e.media_type == MediaType::Movie {
                if let Some((detail, item)) = detail_map.get(&tid) {
                    let mut movie_json = movie_to_arr_json(detail, item, &rf_map);
                    if let Some(map) = movie_json.as_object_mut()
                        && !map.contains_key("digitalRelease")
                        && !map.contains_key("physicalRelease")
                        && !map.contains_key("inCinemas")
                    {
                        map.insert("digitalRelease".to_string(), json!(utc_date));
                    }
                    movie_json
                } else {
                    let mut obj = json!({
                        "id": tid,
                        "title": e.title,
                        "hasFile": e.has_file,
                        "monitored": e.monitored,
                        "digitalRelease": utc_date,
                        "images": [],
                        "genres": [],
                        "tags": [],
                        "ratings": {
                            "imdb": { "votes": 0, "value": 0.0, "type": "user" },
                            "tmdb": { "votes": 0, "value": 0.0, "type": "user" },
                        },
                    });
                    if let Some(map) = obj.as_object_mut() {
                        if e.event_kind == "in_cinemas" {
                            map.insert("inCinemas".to_string(), json!(utc_date));
                        } else if e.event_kind == "physical_release" {
                            map.insert("physicalRelease".to_string(), json!(utc_date));
                        }
                    }
                    obj
                }
            } else {
                let ep_id = e.episode_id.map(|id| id.as_i64()).unwrap_or(0);
                let (mut ep_json, series_json) =
                    if let Some((detail, item)) = detail_map.get(&tid) {
                        let ep = format_single_episode_arr(
                            detail,
                            item,
                            ep_id,
                            include_episode_file,
                            Some(&rf_map),
                        )
                        .unwrap_or_else(|| {
                            json!({
                                "id": ep_id,
                                "seriesId": tid,
                                "tvdbId": 0,
                                "episodeFileId": 0,
                                "seasonNumber": e.season_number.unwrap_or(0),
                                "episodeNumber": e.episode_number.unwrap_or(0),
                                "title": e.episode_title.clone().unwrap_or_else(|| e.title.clone()),
                                "overview": "",
                                "airDate": e.date,
                                "airDateUtc": utc_date,
                                "hasFile": e.has_file,
                                "monitored": e.monitored,
                            })
                        });
                        (ep, series_to_arr_json(detail, item, &rf_map))
                    } else {
                        (
                            json!({
                                "id": ep_id,
                                "seriesId": tid,
                                "tvdbId": 0,
                                "episodeFileId": 0,
                                "seasonNumber": e.season_number.unwrap_or(0),
                                "episodeNumber": e.episode_number.unwrap_or(0),
                                "title": e.episode_title.clone().unwrap_or_else(|| e.title.clone()),
                                "overview": "",
                                "airDate": e.date,
                                "airDateUtc": utc_date,
                                "hasFile": e.has_file,
                                "monitored": e.monitored,
                            }),
                            json!({
                                "id": tid,
                                "title": e.title,
                                "images": [],
                                "genres": [],
                                "tags": [],
                                "seasons": [],
                                "ratings": { "votes": 0, "value": 0.0 },
                            }),
                        )
                    };
                if let Some(map) = ep_json.as_object_mut() {
                    map.entry("airDate".to_string()).or_insert_with(|| json!(e.date));
                    map.entry("airDateUtc".to_string())
                        .or_insert_with(|| json!(utc_date));
                    map.insert("series".to_string(), series_json);
                }
                ep_json
            }
        })
        .collect();
    Ok(Json(Value::Array(out)))
}

// ---------------------------------------------------------------------------
// History (`/history`, `/history/since`, `/history/movie`, `/history/series`)
// ---------------------------------------------------------------------------

fn history_event_type_to_arr(event_type: ActivityEventType, is_movie: bool) -> &'static str {
    match event_type {
        ActivityEventType::Grabbed => "grabbed",
        ActivityEventType::Imported | ActivityEventType::Upgraded => "downloadFolderImported",
        ActivityEventType::Failed
        | ActivityEventType::ImportFailed
        | ActivityEventType::Blocklisted => "downloadFailed",
        ActivityEventType::Deleted => {
            if is_movie {
                "movieFileDeleted"
            } else {
                "episodeFileDeleted"
            }
        }
        ActivityEventType::Relocated => {
            if is_movie {
                "movieFileRenamed"
            } else {
                "episodeFileRenamed"
            }
        }
    }
}

fn parse_event_type_filters(raw_values: &[String]) -> HashSet<ActivityEventType> {
    let mut set = HashSet::new();
    for raw in raw_values {
        match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "grabbed" => {
                set.insert(ActivityEventType::Grabbed);
            }
            "2"
            | "3"
            | "downloadfolderimported"
            | "moviefolderimported"
            | "seriesfolderimported"
            | "imported"
            | "upgraded" => {
                set.insert(ActivityEventType::Imported);
                set.insert(ActivityEventType::Upgraded);
            }
            "4" | "downloadfailed" | "failed" | "import_failed" | "blocklisted" => {
                set.insert(ActivityEventType::Failed);
                set.insert(ActivityEventType::ImportFailed);
                set.insert(ActivityEventType::Blocklisted);
            }
            "5" | "moviefiledeleted" | "episodefiledeleted" | "deleted" => {
                set.insert(ActivityEventType::Deleted);
            }
            "6" | "moviefilerenamed" | "episodefilerenamed" | "relocated" => {
                set.insert(ActivityEventType::Relocated);
            }
            _ => {}
        }
    }
    set
}

fn parse_since_datetime(raw: &str) -> Result<DateTime<Utc>, ArrError> {
    let trimmed = raw.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(dt.with_timezone(&Utc));
    }
    if let Some(date_part) = trimmed.get(..10)
        && let Ok(d) = NaiveDate::parse_from_str(date_part, "%Y-%m-%d")
        && let Some(dt) = d.and_hms_opt(0, 0, 0)
    {
        return Ok(DateTime::<Utc>::from_naive_utc_and_offset(dt, Utc));
    }
    Err(ArrError::bad_request(format!(
        "Invalid 'date' parameter '{raw}'"
    )))
}

async fn format_history_records(
    runtime: &AppRuntime,
    scope: ArrScope,
    items: Vec<ActivityHistoryView>,
    embed: EmbedOptions,
) -> Result<Vec<Value>, ArrError> {
    let fixed_scope_is_movie: Option<bool> = match scope {
        ArrScope::Radarr => Some(true),
        ArrScope::Sonarr => Some(false),
        ArrScope::Library(lib_id) => {
            let lib = runtime.libraries.get(lib_id).await?;
            Some(lib.media_type == MediaType::Movie)
        }
        ArrScope::Unified => None,
    };
    let unified_target_map = if fixed_scope_is_movie.is_none() {
        let target_ids = items
            .iter()
            .filter(|h| h.episode_id.is_none())
            .filter_map(|h| h.version_target_id);
        load_target_scope_map_for_ids(runtime, target_ids).await?
    } else {
        HashMap::new()
    };
    let (detail_map, rf_map) = if embed.any() {
        let tids = items.iter().filter_map(|h| h.version_target_id);
        load_target_detail_and_item_map(runtime, tids).await?
    } else {
        (HashMap::new(), HashMap::new())
    };

    Ok(items
        .into_iter()
        .map(|h| {
            let is_movie = match fixed_scope_is_movie {
                Some(v) => v,
                None => {
                    if h.episode_id.is_some() {
                        false
                    } else if let Some(tid) = h.version_target_id
                        && let Some((_, mt)) = unified_target_map.get(&tid.as_i64())
                    {
                        *mt == MediaType::Movie
                    } else {
                        true
                    }
                }
            };
            let event_type = history_event_type_to_arr(h.event_type, is_movie);
            let tid_opt = h.version_target_id.map(|v| v.as_i64());
            let eid_opt = h.episode_id.map(|e| e.as_i64());
            let mut obj = json!({
                "id": h.id.as_i64(),
                "sourceTitle": h.source_title,
                "languages": [{ "id": 1, "name": "English" }],
                "quality": arr_quality_payload(h.quality.as_deref()),
                "customFormats": [],
                "customFormatScore": h.custom_format_score.unwrap_or(0),
                "qualityCutoffNotMet": false,
                "date": h.created_at,
                "eventType": event_type,
                "downloadId": h.tracked_download_id.map(|t| t.to_string()).unwrap_or_default(),
                "data": flatten_arr_history_data(h.details),
            });
            if let Some(map) = obj.as_object_mut() {
                if is_movie {
                    map.insert("movieId".to_string(), json!(tid_opt.unwrap_or(0)));
                } else {
                    map.insert("seriesId".to_string(), json!(tid_opt.unwrap_or(0)));
                    map.insert("episodeId".to_string(), json!(eid_opt.unwrap_or(0)));
                }
                if let Some(tid) = tid_opt
                    && let Some((detail, item)) = detail_map.get(&tid)
                {
                    if is_movie && embed.include_movie {
                        map.insert("movie".to_string(), movie_to_arr_json(detail, item, &rf_map));
                    }
                    if !is_movie && embed.include_series {
                        map.insert(
                            "series".to_string(),
                            series_to_arr_json(detail, item, &rf_map),
                        );
                    }
                    if !is_movie
                        && embed.include_episode
                        && let Some(eid) = eid_opt
                        && let Some(ep) = format_single_episode_arr(
                            detail,
                            item,
                            eid,
                            embed.include_episode_file,
                            Some(&rf_map),
                        )
                    {
                        map.insert("episode".to_string(), ep);
                    }
                }
            }
            obj
        })
        .collect())
}

async fn fetch_filtered_history(
    runtime: &AppRuntime,
    base_filter: ActivityHistoryFilter,
    episode_ids: Option<&HashSet<i64>>,
    event_types: &HashSet<ActivityEventType>,
    since: Option<DateTime<Utc>>,
) -> Result<Vec<ActivityHistoryView>, ArrError> {
    let mut out = Vec::new();
    for page_num in 1..=MAX_HISTORY_FILTER_SCAN_PAGES {
        let page = runtime
            .acquisition
            .list_activity_history(
                base_filter.clone(),
                PageRequest {
                    page: Some(page_num),
                    page_size: Some(200),
                },
            )
            .await?;
        let mut stop_older = false;
        for h in page.items {
            if let Some(cutoff) = since
                && h.created_at < cutoff
            {
                stop_older = true;
                break;
            }
            if let Some(allow_eps) = episode_ids
                && !h
                    .episode_id
                    .is_some_and(|e| allow_eps.contains(&e.as_i64()))
            {
                continue;
            }
            if !event_types.is_empty() && !event_types.contains(&h.event_type) {
                continue;
            }
            out.push(h);
        }
        if stop_older || !page.has_more {
            break;
        }
    }
    Ok(out)
}

pub async fn list_history(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("queue.view")?;
    let movie_id = q.get_i64("movieId").filter(|v| *v > 0);
    let series_id = q.get_i64("seriesId").filter(|v| *v > 0);
    let mut episode_ids = q.get_i64_set("episodeIds");
    if let Some(eid) = q.get_i64("episodeId").filter(|v| *v > 0) {
        episode_ids.get_or_insert_with(HashSet::new).insert(eid);
    }
    let raw_events = q.get_strings("eventType");
    let event_types = parse_event_type_filters(&raw_events);

    let version_target_id = movie_id.or(series_id).map(VersionTargetId::new);
    let mut media_types = scope_media_types(scope);
    if movie_id.is_some() {
        if !scope.allows_media_type(MediaType::Movie) {
            return Ok(Json(json!({
                "page": q.page().unwrap_or(1).max(1),
                "pageSize": q.page_size().unwrap_or(20).clamp(1, 200),
                "sortKey": q.sort_key().unwrap_or_else(|| "date".to_string()),
                "sortDirection": q.sort_direction().unwrap_or_else(|| "descending".to_string()),
                "totalRecords": 0,
                "records": [],
            })));
        }
        media_types = Some(vec![MediaType::Movie]);
    } else if series_id.is_some() {
        if !scope.allows_media_type(MediaType::Series) {
            return Ok(Json(json!({
                "page": q.page().unwrap_or(1).max(1),
                "pageSize": q.page_size().unwrap_or(20).clamp(1, 200),
                "sortKey": q.sort_key().unwrap_or_else(|| "date".to_string()),
                "sortDirection": q.sort_direction().unwrap_or_else(|| "descending".to_string()),
                "totalRecords": 0,
                "records": [],
            })));
        }
        media_types = Some(vec![MediaType::Series, MediaType::Anime]);
    }

    let base_filter = ActivityHistoryFilter {
        version_target_id,
        event_type: (event_types.len() == 1).then(|| *event_types.iter().next().unwrap()),
        library_id: scope.library_id(),
        media_types,
        ..Default::default()
    };

    let embed = EmbedOptions::from_query(&q);
    let needs_in_memory_filter = episode_ids.is_some()
        || event_types.len() > 1
        || (!raw_events.is_empty() && event_types.is_empty());

    if !needs_in_memory_filter {
        let page = runtime
            .acquisition
            .list_activity_history(
                base_filter,
                PageRequest {
                    page: q.page(),
                    page_size: q.page_size(),
                },
            )
            .await?;
        let records = format_history_records(&runtime, scope, page.items, embed).await?;
        return Ok(Json(json!({
            "page": page.page,
            "pageSize": page.page_size,
            "sortKey": q.sort_key().unwrap_or_else(|| "date".to_string()),
            "sortDirection": q.sort_direction().unwrap_or_else(|| "descending".to_string()),
            "totalRecords": page.total,
            "records": records,
        })));
    }

    let page_num = q.page().unwrap_or(1).max(1);
    let page_size = q.page_size().unwrap_or(20).clamp(1, 200);
    if !raw_events.is_empty() && event_types.is_empty() {
        return Ok(Json(json!({
            "page": page_num,
            "pageSize": page_size,
            "sortKey": q.sort_key().unwrap_or_else(|| "date".to_string()),
            "sortDirection": q.sort_direction().unwrap_or_else(|| "descending".to_string()),
            "totalRecords": 0,
            "records": [],
        })));
    }

    let filtered = fetch_filtered_history(
        &runtime,
        ActivityHistoryFilter {
            event_type: None,
            ..base_filter
        },
        episode_ids.as_ref(),
        &event_types,
        None,
    )
    .await?;
    let total = filtered.len() as u64;
    let offset = usize::try_from((page_num - 1).saturating_mul(page_size)).unwrap_or(usize::MAX);
    let slice: Vec<ActivityHistoryView> = filtered
        .into_iter()
        .skip(offset)
        .take(page_size as usize)
        .collect();
    let records = format_history_records(&runtime, scope, slice, embed).await?;
    Ok(Json(json!({
        "page": page_num,
        "pageSize": page_size,
        "sortKey": q.sort_key().unwrap_or_else(|| "date".to_string()),
        "sortDirection": q.sort_direction().unwrap_or_else(|| "descending".to_string()),
        "totalRecords": total,
        "records": records,
    })))
}

pub async fn list_history_since(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("queue.view")?;
    let since = match q.get_non_empty_str("date") {
        Some(raw) => parse_since_datetime(raw)?,
        None => Utc::now() - Duration::days(1),
    };
    let raw_events = q.get_strings("eventType");
    let event_types = parse_event_type_filters(&raw_events);
    if !raw_events.is_empty() && event_types.is_empty() {
        return Ok(Json(Value::Array(Vec::new())));
    }
    let filtered = fetch_filtered_history(
        &runtime,
        ActivityHistoryFilter {
            library_id: scope.library_id(),
            media_types: scope_media_types(scope),
            ..Default::default()
        },
        None,
        &event_types,
        Some(since),
    )
    .await?;
    let records =
        format_history_records(&runtime, scope, filtered, EmbedOptions::from_query(&q)).await?;
    Ok(Json(Value::Array(records)))
}

pub async fn list_history_movie(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("queue.view")?;
    let movie_id = q
        .get_i64("movieId")
        .filter(|v| *v > 0)
        .ok_or_else(|| ArrError::bad_request("Missing or invalid 'movieId' query parameter"))?;
    let (detail, _) = load_scoped_target_and_item(
        &runtime,
        scope,
        VersionTargetId::new(movie_id),
        true,
        "Movie",
    )
    .await?;
    let raw_events = q.get_strings("eventType");
    let event_types = parse_event_type_filters(&raw_events);
    if !raw_events.is_empty() && event_types.is_empty() {
        return Ok(Json(Value::Array(Vec::new())));
    }
    let filtered = fetch_filtered_history(
        &runtime,
        ActivityHistoryFilter {
            version_target_id: Some(detail.summary.id),
            library_id: Some(detail.summary.library_id),
            media_types: Some(vec![MediaType::Movie]),
            ..Default::default()
        },
        None,
        &event_types,
        None,
    )
    .await?;
    let records =
        format_history_records(&runtime, scope, filtered, EmbedOptions::from_query(&q)).await?;
    Ok(Json(Value::Array(records)))
}

pub async fn list_history_series(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("queue.view")?;
    let series_id = q
        .get_i64("seriesId")
        .filter(|v| *v > 0)
        .ok_or_else(|| ArrError::bad_request("Missing or invalid 'seriesId' query parameter"))?;
    let (detail, _) = load_scoped_target_and_item(
        &runtime,
        scope,
        VersionTargetId::new(series_id),
        false,
        "Series",
    )
    .await?;
    let season_ep_filter: Option<HashSet<i64>> = q.get_i32("seasonNumber").map(|sn| {
        detail
            .episodes
            .iter()
            .filter(|e| e.season_number == sn)
            .map(|e| e.episode_id.as_i64())
            .collect()
    });
    let raw_events = q.get_strings("eventType");
    let event_types = parse_event_type_filters(&raw_events);
    if !raw_events.is_empty() && event_types.is_empty() {
        return Ok(Json(Value::Array(Vec::new())));
    }
    let filtered = fetch_filtered_history(
        &runtime,
        ActivityHistoryFilter {
            version_target_id: Some(detail.summary.id),
            library_id: Some(detail.summary.library_id),
            media_types: Some(vec![MediaType::Series, MediaType::Anime]),
            ..Default::default()
        },
        season_ep_filter.as_ref(),
        &event_types,
        None,
    )
    .await?;
    let records =
        format_history_records(&runtime, scope, filtered, EmbedOptions::from_query(&q)).await?;
    Ok(Json(Value::Array(records)))
}

// ---------------------------------------------------------------------------
// Wanted (`/wanted/missing`, `/wanted/cutoff`)
// ---------------------------------------------------------------------------

async fn format_wanted_records(
    runtime: &AppRuntime,
    items: Vec<marquee_core::WantedItemView>,
    is_missing: bool,
    embed: EmbedOptions,
) -> Result<Vec<Value>, ArrError> {
    let has_file = !is_missing;
    let (detail_map, rf_map) = load_target_detail_and_item_map(
        runtime,
        items.iter().map(|w| w.version_target_id),
    )
    .await?;

    Ok(items
        .into_iter()
        .map(|w| {
            let tid = w.version_target_id.as_i64();
            if w.media_type == MediaType::Movie {
                if let Some((detail, item)) = detail_map.get(&tid) {
                    movie_to_arr_json(detail, item, &rf_map)
                } else {
                    json!({
                        "id": tid,
                        "title": w.title,
                        "year": w.year.unwrap_or(0),
                        "monitored": true,
                        "hasFile": has_file,
                        "images": [],
                        "genres": [],
                        "tags": [],
                        "ratings": {
                            "imdb": { "votes": 0, "value": 0.0, "type": "user" },
                            "tmdb": { "votes": 0, "value": 0.0, "type": "user" },
                        },
                    })
                }
            } else {
                let ep_id = w.episode_id.map(|e| e.as_i64()).unwrap_or(0);
                let air_date_utc = format_arr_utc_datetime(w.air_date.as_deref());
                let (mut ep_json, series_json) =
                    if let Some((detail, item)) = detail_map.get(&tid) {
                        let ep = format_single_episode_arr(
                            detail,
                            item,
                            ep_id,
                            embed.include_episode_file,
                            Some(&rf_map),
                        )
                        .unwrap_or_else(|| {
                            json!({
                                "id": ep_id,
                                "seriesId": tid,
                                "tvdbId": 0,
                                "episodeFileId": 0,
                                "seasonNumber": w.season_number.unwrap_or(0),
                                "episodeNumber": w.episode_number.unwrap_or(0),
                                "title": w.episode_title.clone().unwrap_or_else(|| w.title.clone()),
                                "overview": "",
                                "monitored": true,
                                "hasFile": has_file,
                            })
                        });
                        (ep, Some(series_to_arr_json(detail, item, &rf_map)))
                    } else {
                        (
                            json!({
                                "id": ep_id,
                                "seriesId": tid,
                                "tvdbId": 0,
                                "episodeFileId": 0,
                                "seasonNumber": w.season_number.unwrap_or(0),
                                "episodeNumber": w.episode_number.unwrap_or(0),
                                "title": w.episode_title.clone().unwrap_or_else(|| w.title.clone()),
                                "overview": "",
                                "monitored": true,
                                "hasFile": has_file,
                            }),
                            None,
                        )
                    };
                if let Some(map) = ep_json.as_object_mut() {
                    if let Some(ad) = w.air_date {
                        map.entry("airDate".to_string()).or_insert_with(|| json!(ad));
                    }
                    if let Some(utc) = air_date_utc {
                        map.entry("airDateUtc".to_string())
                            .or_insert_with(|| json!(utc));
                    }
                    if embed.include_series
                        && let Some(sj) = series_json
                    {
                        map.insert("series".to_string(), sj);
                    }
                }
                ep_json
            }
        })
        .collect())
}

pub async fn list_wanted_missing(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let res = runtime
        .read_models
        .wanted_missing(WantedFilter {
            library_id: scope.library_id(),
            media_type: None,
            media_types: scope_media_types(scope),
            include_unreleased: false,
            page: q.page(),
            page_size: q.page_size(),
        })
        .await?;
    let records =
        format_wanted_records(&runtime, res.items, true, EmbedOptions::from_query(&q)).await?;
    Ok(Json(json!({
        "page": res.page,
        "pageSize": res.page_size,
        "sortKey": q.sort_key().unwrap_or_else(|| "airDateUtc".to_string()),
        "sortDirection": q.sort_direction().unwrap_or_else(|| "descending".to_string()),
        "totalRecords": res.total,
        "records": records,
    })))
}

pub async fn list_wanted_cutoff(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let res = runtime
        .read_models
        .wanted_cutoff(WantedFilter {
            library_id: scope.library_id(),
            media_type: None,
            media_types: scope_media_types(scope),
            include_unreleased: false,
            page: q.page(),
            page_size: q.page_size(),
        })
        .await?;
    let records =
        format_wanted_records(&runtime, res.items, false, EmbedOptions::from_query(&q)).await?;
    Ok(Json(json!({
        "page": res.page,
        "pageSize": res.page_size,
        "sortKey": q.sort_key().unwrap_or_else(|| "airDateUtc".to_string()),
        "sortDirection": q.sort_direction().unwrap_or_else(|| "descending".to_string()),
        "totalRecords": res.total,
        "records": records,
    })))
}

pub async fn manual_import_scan(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    query: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.manage")?;
    let folder = query
        .get_non_empty_str("folder")
        .ok_or_else(|| ArrError::bad_request("Query parameter 'folder' is required"))?;
    runtime
        .ensure_path_within_configured_roots(
            &principal,
            std::path::Path::new(folder),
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
        None
    };
    let filter_existing = query.get_bool("filterExistingFiles").unwrap_or(true);

    let mut candidates = runtime
        .importer
        .scan_manual_import(std::path::Path::new(folder), target_id, filter_existing)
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

    let items: Vec<Value> = candidates
        .into_iter()
        .enumerate()
        .map(|(idx, c)| {
            let rejections: Vec<Value> = c
                .rejections
                .into_iter()
                .map(|r| json!({ "reason": r, "type": "permanent" }))
                .collect();
            let media_type = c
                .version_target_id
                .and_then(|tid| target_map.get(&tid.as_i64()).map(|&(_, mt)| mt));
            let movie_id = match media_type {
                Some(marquee_domain::MediaType::Movie) => c.version_target_id.map(|t| t.as_i64()),
                _ => None,
            };
            let series_id = match media_type {
                Some(marquee_domain::MediaType::Series | marquee_domain::MediaType::Anime) => {
                    c.version_target_id.map(|t| t.as_i64())
                }
                _ => None,
            };
            json!({
                "id": (idx as i64) + 1,
                "path": c.path,
                "relativePath": c.relative_path,
                "name": c.name,
                "size": c.size_bytes,
                "movieId": movie_id,
                "seriesId": series_id,
                "seasonNumber": c.parsed.season,
                "episodes": c.episode_ids.iter().map(|e| json!({ "id": e.as_i64() })).collect::<Vec<_>>(),
                "quality": arr_quality_payload(Some(&c.quality)),
                "releaseGroup": c.parsed.release_group,
                "rejections": rejections,
            })
        })
        .collect();
    Ok(Json(Value::Array(items)))
}

pub async fn manual_import_execute(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.manage")?;
    let items: Vec<&Value> = if let Some(arr) = body.as_array() {
        arr.iter().collect()
    } else if body.is_object() {
        vec![&body]
    } else {
        return Err(ArrError::bad_request(
            "Expected JSON array or object for manual import",
        ));
    };
    if items.len() > MAX_COMMAND_TARGET_IDS {
        return Err(ArrError::bad_request(format!(
            "Manual import batch cannot exceed {MAX_COMMAND_TARGET_IDS} items"
        )));
    }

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
                            &runtime,
                            std::iter::once(VersionTargetId::new(mid)),
                        )
                        .await?;
                        scope_map
                            .get(&mid)
                            .map(|&(_, mt)| mt == marquee_domain::MediaType::Movie)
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
            &runtime,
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
        let mode = match obj
            .get("importMode")
            .and_then(Value::as_str)
            .unwrap_or("auto")
            .to_ascii_lowercase()
            .as_str()
        {
            "copy" => ImportMode::Copy,
            "move" => ImportMode::Move,
            _ => ImportMode::Auto,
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
                &principal,
                std::path::Path::new(path),
                "Importing files outside configured library root folders or remote path mappings requires system.settings permission",
            )
            .await?;
        validated_requests.push((
            target_id,
            is_movie,
            ImportFileRequest {
                source_path: std::path::PathBuf::from(path),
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
    Ok(Json(Value::Array(results)))
}

pub async fn rename_preview(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    query: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let target_id = query
        .get_i64("movieId")
        .or_else(|| query.get_i64("seriesId"))
        .filter(|&id| id > 0)
        .ok_or_else(|| ArrError::bad_request("Query parameter 'movieId' or 'seriesId' is required"))?;
    let is_movie = query.get_i64("movieId").is_some();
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

pub async fn mark_history_failed(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("queue.manage")?;
    if scope != ArrScope::Unified {
        let mut visible = false;
        for page_num in 1..=MAX_HISTORY_FILTER_SCAN_PAGES {
            let page = runtime
                .acquisition
                .list_activity_history(
                    ActivityHistoryFilter {
                        library_id: scope.library_id(),
                        media_types: scope_media_types(scope),
                        ..Default::default()
                    },
                    PageRequest {
                        page: Some(page_num),
                        page_size: Some(200),
                    },
                )
                .await?;
            if page.items.iter().any(|h| h.id.as_i64() == id) {
                visible = true;
                break;
            }
            if !page.has_more {
                break;
            }
        }
        if !visible {
            return Err(ArrError::not_found(format!(
                "History entry {id} not found"
            )));
        }
    }
    let res = runtime
        .acquisition
        .mark_history_failed(ActivityHistoryId::new(id))
        .await?;
    if let Some(tid) = res.version_target_id {
        let mut payload = json!({
            "version_target_id": tid.as_i64(),
            "arr_scope": scope.scope_tag(),
        });
        if let Some(lib_id) = scope.library_id()
            && let Some(obj) = payload.as_object_mut()
        {
            obj.insert("library_id".to_string(), json!(lib_id.as_i64()));
        }
        let _ = runtime
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: JOB_TARGET_SEARCH.to_string(),
                queue_class: QueueClass::ExternalApi,
                dedup_key: Some(target_search_dedup_key(tid.as_i64())),
                priority: 10,
                payload,
                max_attempts: 1,
                created_by_user_id: Some(principal.user_id),
            })
            .await;
    }
    Ok(Json(json!({})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_event_types_emit_exact_arr_camel_case() {
        assert_eq!(
            history_event_type_to_arr(ActivityEventType::Grabbed, true),
            "grabbed"
        );
        assert_eq!(
            history_event_type_to_arr(ActivityEventType::Imported, true),
            "downloadFolderImported"
        );
        assert_eq!(
            history_event_type_to_arr(ActivityEventType::Upgraded, false),
            "downloadFolderImported"
        );
        assert_eq!(
            history_event_type_to_arr(ActivityEventType::Failed, true),
            "downloadFailed"
        );
        assert_eq!(
            history_event_type_to_arr(ActivityEventType::Deleted, true),
            "movieFileDeleted"
        );
        assert_eq!(
            history_event_type_to_arr(ActivityEventType::Deleted, false),
            "episodeFileDeleted"
        );
        assert_eq!(
            history_event_type_to_arr(ActivityEventType::Relocated, true),
            "movieFileRenamed"
        );
        assert_eq!(
            history_event_type_to_arr(ActivityEventType::Relocated, false),
            "episodeFileRenamed"
        );
    }

    #[test]
    fn format_timeleft_and_synthetic_queue_id_are_valid() {
        assert_eq!(format_timeleft(None), None);
        assert_eq!(format_timeleft(Some(-10)), None);
        assert_eq!(format_timeleft(Some(3661)).as_deref(), Some("01:01:01"));
        assert_eq!(format_timeleft(Some(90061)).as_deref(), Some("1.01:01:01"));

        let id1 = synthetic_queue_id("1", "abc123");
        let id2 = synthetic_queue_id("1", "abc123");
        let id3 = synthetic_queue_id("1", "def456");
        assert!(id1 > 0);
        assert_eq!(id1, id2);
        assert_ne!(id1, id3);
    }

    #[test]
    fn parse_event_type_filters_accepts_arr_strings_and_integers() {
        let s = parse_event_type_filters(&["1".to_string(), "downloadFolderImported".to_string()]);
        assert!(s.contains(&ActivityEventType::Grabbed));
        assert!(s.contains(&ActivityEventType::Imported));
        assert!(s.contains(&ActivityEventType::Upgraded));
        assert!(!s.contains(&ActivityEventType::Deleted));
    }
}
