use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};
use chrono::{Duration, NaiveDate, Utc};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use marquee_core::jobs::{
    DEDUP_CDH, DEDUP_CONFIG_BACKUP, DEDUP_LIBRARY_SCAN_ALL, DEDUP_MISSING_UPGRADE_SWEEP,
    DEDUP_RSS_SYNC, library_scan_dedup_key,
};
use marquee_core::{
    ActivityHistoryFilter, AppRuntime, AuthPrincipal, CoreError, EnqueueJobRequest,
    JOB_COLLECTION_SYNC, JOB_COMPLETED_DOWNLOAD_HANDLING, JOB_CONFIG_BACKUP, JOB_LIBRARY_RESCAN,
    JOB_LIBRARY_SCAN, JOB_LIBRARY_SCAN_ALL, JOB_METADATA_REFRESH, JOB_MISSING_UPGRADE_SWEEP,
    JOB_ORGANIZE_APPLY, JOB_ORGANIZE_APPLY_BULK, JOB_ROUTING_RECONCILE_APPLY, JOB_RSS_SYNC,
    JOB_TARGET_MOVE, JOB_TARGET_SEARCH, JobView, PageRequest, WantedFilter,
};
use marquee_domain::{JobId, JobState, LibraryId, MediaType, QueueClass, VersionTargetId};

use crate::quality::canonical_quality_id;
use crate::{ArrError, ArrId, ArrPrincipal, ArrScope, ArrScopeExt};

const MAX_COMMAND_NAME_LEN: usize = 128;
const MAX_COMMAND_LIST_RESULTS: usize = 50;
const MAX_COMMAND_SCAN_PAGES: u64 = 5;
const MAX_CALENDAR_SPAN_DAYS: i64 = 366;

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

pub async fn run_command(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    let Some(body_obj) = body.as_object() else {
        return Err(ArrError::bad_request("Command body must be a JSON object"));
    };
    let name = body_obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ArrError::bad_request("Command 'name' is required"))?;
    if name.chars().count() > MAX_COMMAND_NAME_LEN || name.chars().any(char::is_control) {
        return Err(ArrError::bad_request("Invalid command 'name'"));
    }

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
        | "CutoffUnmetEpisodeSearch" => {
            principal.require_permission("queue.manage")?;
        }
        _ => principal.require_permission("library.manage")?,
    }

    let (job_kind, queue_class) = match name {
        "RefreshMovie" | "RescanMovie" | "RefreshSeries" | "RescanSeries" | "RescanFolders" => {
            (JOB_LIBRARY_RESCAN, QueueClass::DiskIo)
        }
        "DownloadedMoviesScan" | "DownloadedEpisodesScan" | "RefreshMonitoredDownloads" => {
            (JOB_COMPLETED_DOWNLOAD_HANDLING, QueueClass::DiskIo)
        }
        "RssSync" => (JOB_RSS_SYNC, QueueClass::ExternalApi),
        "MoviesSearch" | "SeriesSearch" | "SeasonSearch" | "EpisodeSearch"
        | "MissingMoviesSearch" | "MissingEpisodeSearch" | "CutoffUnmetMoviesSearch"
        | "CutoffUnmetEpisodeSearch" => (JOB_MISSING_UPGRADE_SWEEP, QueueClass::ExternalApi),
        "Backup" => (JOB_CONFIG_BACKUP, QueueClass::DiskIo),
        _ => (JOB_LIBRARY_SCAN, QueueClass::DiskIo),
    };

    // Build a sanitized payload so callers cannot smuggle internal JobEngine control fields
    // (such as `version_target_id`, `media_item_id`, or cross-scope `library_id`) to escape scope.
    let mut payload_map = Map::new();
    for key in ALLOWED_ARR_COMMAND_FIELDS {
        if let Some(val) = body_obj.get(*key) {
            payload_map.insert((*key).to_string(), val.clone());
        }
    }
    payload_map.insert("arr_command".to_string(), json!(name));
    payload_map.insert("arr_scope".to_string(), json!(scope.scope_tag()));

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
        payload_map.insert("library_id".to_string(), json!(lib_id.as_i64()));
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
        payload_map.insert("library_id".to_string(), json!(lib.id.as_i64()));
    }

    let scoped_library_id = payload_map.get("library_id").and_then(Value::as_i64);
    let dedup_key = match job_kind {
        JOB_COMPLETED_DOWNLOAD_HANDLING => Some(DEDUP_CDH.to_string()),
        JOB_RSS_SYNC => Some(DEDUP_RSS_SYNC.to_string()),
        JOB_MISSING_UPGRADE_SWEEP => Some(DEDUP_MISSING_UPGRADE_SWEEP.to_string()),
        JOB_CONFIG_BACKUP => Some(DEDUP_CONFIG_BACKUP.to_string()),
        JOB_LIBRARY_RESCAN => Some(
            scoped_library_id
                .map(library_scan_dedup_key)
                .unwrap_or_else(|| DEDUP_LIBRARY_SCAN_ALL.to_string()),
        ),
        JOB_LIBRARY_SCAN => scoped_library_id.map(library_scan_dedup_key),
        _ => None,
    };

    let payload = Value::Object(payload_map);

    let enqueued = runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: job_kind.to_string(),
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
pub struct ArrPageQuery {
    pub page: Option<u64>,
    pub page_size: Option<u64>,
    pub sort_key: Option<String>,
    pub sort_direction: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArrQueueDeleteQuery {
    #[serde(default = "default_true")]
    pub remove_from_client: bool,
    #[serde(default)]
    pub blocklist: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArrQueueBulkDeleteBody {
    #[serde(default)]
    pub ids: Vec<i64>,
}

fn default_true() -> bool {
    true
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
) -> Vec<(&'a marquee_core::QueueEntryView, Option<MediaType>)> {
    let mut out = Vec::new();
    for entry in entries {
        let target_info = entry
            .tracked_download
            .as_ref()
            .and_then(|t| t.version_target_id)
            .and_then(|tid| target_map.get(&tid.as_i64()).copied());
        match (scope, target_info) {
            (ArrScope::Unified, info) => out.push((entry, info.map(|(_, mt)| mt))),
            (_, Some((lib_id, mt))) if scope.allows_library(lib_id, mt) => {
                out.push((entry, Some(mt)));
            }
            _ => {}
        }
    }
    out
}

fn queue_entry_to_arr(
    entry: &marquee_core::QueueEntryView,
    media_type: Option<MediaType>,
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
    json!({
        "id": td.map(|t| t.id.as_i64()).unwrap_or(0),
        "movieId": movie_id,
        "seriesId": series_id,
        "title": entry.item.title,
        "size": total,
        "sizeleft": remaining,
        "status": entry.item.status,
        "trackedDownloadStatus": td.map(|t| t.state.as_str()).unwrap_or("ok"),
        "trackedDownloadState": td.map(|t| t.state.as_str()).unwrap_or("downloading"),
        "statusMessages": td.and_then(|t| t.status_message.clone()).map(|m| vec![json!({ "title": m, "messages": [m] })]).unwrap_or_default(),
        "downloadId": entry.item.external_id,
        "protocol": entry.item.protocol.as_str(),
        "downloadClient": entry.item.client_name,
        "indexer": td.and_then(|t| t.indexer_name.clone()).unwrap_or_default(),
        "outputPath": entry.item.mapped_output_path.clone().or_else(|| entry.item.remote_output_path.clone()),
    })
}

pub async fn list_queue(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Query(q): Query<ArrPageQuery>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("queue.view")?;
    let all = runtime.acquisition.list_queue().await?;
    let target_map = load_target_scope_map_for_queue(&runtime, &all).await?;
    let scoped = filter_queue_for_scope(&all, &target_map, scope);
    let total = scoped.len() as u64;
    let page = q.page.unwrap_or(1).max(1);
    let page_size = q.page_size.unwrap_or(20).clamp(1, 200);
    let offset = usize::try_from((page - 1).saturating_mul(page_size)).unwrap_or(usize::MAX);
    let records: Vec<Value> = scoped
        .into_iter()
        .skip(offset)
        .take(page_size as usize)
        .map(|(entry, mt)| queue_entry_to_arr(entry, mt))
        .collect();
    Ok(Json(json!({
        "page": page,
        "pageSize": page_size,
        "sortKey": q.sort_key.unwrap_or_else(|| "timeleft".to_string()),
        "sortDirection": q.sort_direction.unwrap_or_else(|| "ascending".to_string()),
        "totalRecords": total,
        "records": records,
    })))
}

pub async fn delete_queue_item(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
    Query(q): Query<ArrQueueDeleteQuery>,
) -> Result<StatusCode, ArrError> {
    principal.require_permission("queue.manage")?;
    let all = runtime.acquisition.list_queue().await?;
    let target_map = load_target_scope_map_for_queue(&runtime, &all).await?;
    let scoped = filter_queue_for_scope(&all, &target_map, scope);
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
            q.remove_from_client,
            q.remove_from_client,
            q.blocklist,
        )
        .await?;
    Ok(StatusCode::OK)
}

pub async fn delete_queue_bulk(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Query(q): Query<ArrQueueDeleteQuery>,
    Json(body): Json<ArrQueueBulkDeleteBody>,
) -> Result<StatusCode, ArrError> {
    principal.require_permission("queue.manage")?;
    if body.ids.len() > 200 {
        return Err(ArrError::bad_request("ids cannot exceed 200 entries"));
    }
    let all = runtime.acquisition.list_queue().await?;
    let target_map = load_target_scope_map_for_queue(&runtime, &all).await?;
    let scoped = filter_queue_for_scope(&all, &target_map, scope);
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
                    q.remove_from_client,
                    q.remove_from_client,
                    q.blocklist,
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
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("queue.view")?;
    let all = runtime.acquisition.list_queue().await?;
    let target_map = load_target_scope_map_for_queue(&runtime, &all).await?;
    let scoped = filter_queue_for_scope(&all, &target_map, scope);
    Ok(Json(Value::Array(
        scoped
            .into_iter()
            .map(|(entry, mt)| queue_entry_to_arr(entry, mt))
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
    let scoped = filter_queue_for_scope(&all, &target_map, scope);
    let total = scoped.len();
    let errors = scoped
        .iter()
        .filter(|(e, _)| {
            e.tracked_download
                .as_ref()
                .is_some_and(|t| t.state.as_str().contains("fail"))
        })
        .count();
    Ok(Json(json!({
        "totalCount": total,
        "count": total,
        "unknownCount": 0,
        "errors": errors > 0,
        "warnings": false,
        "unknownErrors": false,
        "unknownWarnings": false,
    })))
}

// ---------------------------------------------------------------------------
// Calendar (`/calendar`)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArrCalendarQuery {
    pub start: Option<String>,
    pub end: Option<String>,
    #[serde(default)]
    pub unmonitored: bool,
}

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
    Query(q): Query<ArrCalendarQuery>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("calendar.view")?;
    let today = Utc::now().date_naive();
    let start = parse_arr_date(q.start.as_deref(), today);
    let end = parse_arr_date(q.end.as_deref(), start + Duration::days(30));
    if end < start {
        return Ok(Json(Value::Array(Vec::new())));
    }
    if (end - start).num_days() > MAX_CALENDAR_SPAN_DAYS {
        return Err(ArrError::bad_request(format!(
            "Calendar date range cannot exceed {MAX_CALENDAR_SPAN_DAYS} days"
        )));
    }

    let entries = runtime
        .read_models
        .calendar(start, end, q.unmonitored)
        .await?;
    let out: Vec<Value> = entries
        .into_iter()
        .filter(|e| scope.allows_library(e.library_id, e.media_type))
        .map(|e| {
            if e.media_type == MediaType::Movie {
                json!({
                    "id": e.version_target_id.as_i64(),
                    "title": e.title,
                    "hasFile": e.has_file,
                    "monitored": e.monitored,
                    "digitalRelease": e.date,
                })
            } else {
                json!({
                    "id": e.episode_id.map(|id| id.as_i64()).unwrap_or(0),
                    "seriesId": e.version_target_id.as_i64(),
                    "seasonNumber": e.season_number.unwrap_or(0),
                    "episodeNumber": e.episode_number.unwrap_or(0),
                    "title": e.episode_title.unwrap_or_else(|| e.title.clone()),
                    "airDate": e.date,
                    "hasFile": e.has_file,
                    "monitored": e.monitored,
                })
            }
        })
        .collect();
    Ok(Json(Value::Array(out)))
}

// ---------------------------------------------------------------------------
// History (`/history`)
// ---------------------------------------------------------------------------

pub async fn list_history(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Query(q): Query<ArrPageQuery>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("queue.view")?;
    let page = runtime
        .acquisition
        .list_activity_history(
            ActivityHistoryFilter {
                library_id: scope.library_id(),
                media_types: scope_media_types(scope),
                ..Default::default()
            },
            PageRequest {
                page: q.page,
                page_size: q.page_size,
            },
        )
        .await?;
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
        let target_ids = page
            .items
            .iter()
            .filter(|h| h.episode_id.is_none())
            .filter_map(|h| h.version_target_id);
        load_target_scope_map_for_ids(&runtime, target_ids).await?
    } else {
        HashMap::new()
    };

    let records: Vec<Value> = page
        .items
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
            let quality_name = h.quality.unwrap_or_else(|| "Unknown".to_string());
            json!({
                "id": h.id.as_i64(),
                "movieId": if is_movie { h.version_target_id.map(|v| v.as_i64()) } else { None },
                "seriesId": if !is_movie { h.version_target_id.map(|v| v.as_i64()) } else { None },
                "episodeId": h.episode_id.map(|e| e.as_i64()),
                "sourceTitle": h.source_title,
                "quality": {
                    "quality": {
                        "id": canonical_quality_id(&quality_name),
                        "name": quality_name,
                    },
                    "revision": {
                        "version": 1,
                        "real": 0,
                        "isRepack": false,
                    }
                },
                "date": h.created_at,
                "eventType": h.event_type.as_str(),
                "downloadId": h.tracked_download_id.map(|t| t.to_string()),
                "data": h.details,
            })
        })
        .collect();
    Ok(Json(json!({
        "page": page.page,
        "pageSize": page.page_size,
        "sortKey": q.sort_key.unwrap_or_else(|| "date".to_string()),
        "sortDirection": q.sort_direction.unwrap_or_else(|| "descending".to_string()),
        "totalRecords": page.total,
        "records": records,
    })))
}

// ---------------------------------------------------------------------------
// Wanted (`/wanted/missing`, `/wanted/cutoff`)
// ---------------------------------------------------------------------------

fn wanted_item_to_arr(w: marquee_core::WantedItemView, is_missing: bool) -> Value {
    let has_file = !is_missing;
    if w.media_type == MediaType::Movie {
        json!({
            "id": w.version_target_id.as_i64(),
            "title": w.title,
            "year": w.year.unwrap_or(0),
            "monitored": true,
            "hasFile": has_file,
        })
    } else {
        json!({
            "id": w.episode_id.map(|e| e.as_i64()).unwrap_or(0),
            "seriesId": w.version_target_id.as_i64(),
            "seasonNumber": w.season_number.unwrap_or(0),
            "episodeNumber": w.episode_number.unwrap_or(0),
            "title": w.episode_title.unwrap_or_else(|| w.title.clone()),
            "airDate": w.air_date,
            "monitored": true,
            "hasFile": has_file,
        })
    }
}

pub async fn list_wanted_missing(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Query(q): Query<ArrPageQuery>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let res = runtime
        .read_models
        .wanted_missing(WantedFilter {
            library_id: scope.library_id(),
            media_type: None,
            media_types: scope_media_types(scope),
            include_unreleased: false,
            page: q.page,
            page_size: q.page_size,
        })
        .await?;
    let records: Vec<Value> = res
        .items
        .into_iter()
        .map(|w| wanted_item_to_arr(w, true))
        .collect();
    Ok(Json(json!({
        "page": res.page,
        "pageSize": res.page_size,
        "sortKey": q.sort_key.unwrap_or_else(|| "airDateUtc".to_string()),
        "sortDirection": q.sort_direction.unwrap_or_else(|| "descending".to_string()),
        "totalRecords": res.total,
        "records": records,
    })))
}

pub async fn list_wanted_cutoff(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Query(q): Query<ArrPageQuery>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let res = runtime
        .read_models
        .wanted_cutoff(WantedFilter {
            library_id: scope.library_id(),
            media_type: None,
            media_types: scope_media_types(scope),
            include_unreleased: false,
            page: q.page,
            page_size: q.page_size,
        })
        .await?;
    let records: Vec<Value> = res
        .items
        .into_iter()
        .map(|w| wanted_item_to_arr(w, false))
        .collect();
    Ok(Json(json!({
        "page": res.page,
        "pageSize": res.page_size,
        "sortKey": q.sort_key.unwrap_or_else(|| "airDateUtc".to_string()),
        "sortDirection": q.sort_direction.unwrap_or_else(|| "descending".to_string()),
        "totalRecords": res.total,
        "records": records,
    })))
}
