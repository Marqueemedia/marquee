//! Arr v3 `/command` dispatcher, status polling, and visibility scoping.
//!
//! Owns command allowlisting, pre-body/per-command RBAC, scope sanitization, and job-list
//! visibility filtering across `search`, `library`, and `downloaded_scan` submodules.
//! Does *not* execute jobs or query SeaORM (`marquee-core::jobs`).
//! Invariants: `Backup` forces `config_json` for non-admin callers (H-2); `GET /command*` requires
//! `library.view || queue.view || system.settings` and checks per-job visibility (H-3).

mod downloaded_scan;
mod library;
mod search;

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde_json::{Map, Value, json};

use marquee_core::jobs::{
    DEDUP_CDH, DEDUP_CONFIG_BACKUP, DEDUP_LIBRARY_SCAN_ALL, DEDUP_RSS_SYNC,
    JOB_HOUSEKEEPING_PRUNING, is_library_job_kind, is_queue_job_kind, library_scan_dedup_key,
};
use marquee_core::{
    AppRuntime, AuthMethod, AuthPrincipal, EnqueueJobRequest, JOB_COLLECTION_SYNC,
    JOB_COMPLETED_DOWNLOAD_HANDLING, JOB_CONFIG_BACKUP, JOB_LIBRARY_RESCAN,
    JOB_RECYCLE_BIN_CLEANUP, JOB_RSS_SYNC, JobView, PageRequest,
};
use marquee_domain::{JobId, JobState, LibraryId, MediaType, QueueClass};

use crate::{
    ArrAuditContext, ArrError, ArrId, ArrRequireAnyCommandPermission, ArrRequireCommandRead,
    ArrScope, ArrScopeExt, parse_optional_strict_positive_i64, parse_strict_positive_i64_array,
    resolve_scope_media_types,
};

use self::downloaded_scan::handle_downloaded_scan_command;
use self::library::{
    handle_clear_blocklist_command, handle_rename_command, handle_targeted_refresh_or_rescan,
};
use self::search::{handle_sweep_command, handle_targeted_search_command};

const MAX_COMMAND_NAME_LEN: usize = 128;
const MAX_COMMAND_LIST_RESULTS: usize = 50;
const MAX_COMMAND_SCAN_PAGES: u64 = 5;

const ALLOWED_ARR_COMMAND_FIELDS: &[&str] = &[
    "name",
    "movieId",
    "movieIds",
    "seriesId",
    "seriesIds",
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
        return principal.has_permission("library.view");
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

pub(super) fn job_to_arr_command(job: &JobView) -> Value {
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

pub(super) fn collect_strict_body_i64_ids(
    body_obj: &Map<String, Value>,
    single_key: &str,
    multi_key: &str,
    max_len: usize,
) -> Result<(Vec<i64>, bool), ArrError> {
    let single = parse_optional_strict_positive_i64(body_obj, single_key)?;
    let multi_opt = match body_obj.get(multi_key) {
        None | Some(Value::Null) => None,
        Some(v) => Some(parse_strict_positive_i64_array(v, multi_key, max_len)?),
    };
    let explicit = single.is_some() || multi_opt.is_some();
    let mut ids = Vec::new();
    let mut seen = std::collections::HashSet::new();
    if let Some(id) = single
        && seen.insert(id)
    {
        ids.push(id);
    }
    if let Some(multi) = multi_opt {
        for id in multi {
            if seen.insert(id) {
                ids.push(id);
            }
        }
    }
    if ids.len() > max_len {
        return Err(ArrError::bad_request(format!(
            "Combined '{single_key}'/'{multi_key}' IDs cannot exceed {max_len} entries"
        )));
    }
    Ok((ids, explicit))
}

pub(super) fn ensure_target_in_scoped_library(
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

pub(super) async fn enqueue_arr_command_job(
    runtime: &AppRuntime,
    scope: ArrScope,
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
    if enqueued.deduplicated
        && (!job_visible_in_scope(&job, scope) || !job_visible_to_principal(&job, principal))
    {
        return Err(ArrError::conflict(
            "A conflicting background job is already queued or running",
        ));
    }
    Ok((StatusCode::CREATED, Json(job_to_arr_command(&job))))
}

fn canonical_arr_command_name(raw: &str) -> Option<&'static str> {
    const KNOWN: &[&str] = &[
        "Backup",
        "CheckHealth",
        "CleanUpRecycleBin",
        "DownloadedMoviesScan",
        "DownloadedEpisodesScan",
        "Housekeeping",
        "ManualImport",
        "RefreshCollections",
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

fn untargeted_scan_dedup_key(scope: ArrScope, scoped_library_id: Option<i64>) -> String {
    if let Some(lib_id) = scoped_library_id {
        return library_scan_dedup_key(lib_id);
    }
    match scope {
        ArrScope::Radarr => "library_scan:radarr".to_string(),
        ArrScope::Sonarr => "library_scan:sonarr".to_string(),
        ArrScope::Unified => DEDUP_LIBRARY_SCAN_ALL.to_string(),
        ArrScope::Library(lib_id) => library_scan_dedup_key(lib_id.as_i64()),
    }
}

async fn ensure_command_media_scope(
    runtime: &AppRuntime,
    scope: ArrScope,
    scoped_library_id: Option<i64>,
    is_movie_cmd: bool,
    cmd_name: &str,
) -> Result<(), ArrError> {
    let allowed_mts = if let Some(lib_id) = scoped_library_id {
        let lib = runtime.libraries.get(LibraryId::new(lib_id)).await?;
        Some(vec![lib.media_type])
    } else {
        resolve_scope_media_types(runtime, scope).await?
    };
    let ok = if is_movie_cmd {
        allowed_mts
            .as_ref()
            .is_none_or(|mts| mts.contains(&MediaType::Movie))
    } else {
        allowed_mts
            .as_ref()
            .is_none_or(|mts| mts.contains(&MediaType::Series) || mts.contains(&MediaType::Anime))
    };
    if !ok {
        return Err(ArrError::bad_request(format!(
            "Command '{cmd_name}' is not valid for this Arr scope"
        )));
    }
    Ok(())
}

fn require_command_permission(name: &str, principal: &AuthPrincipal) -> Result<(), ArrError> {
    match name {
        "CleanUpRecycleBin" => {
            principal.require_permission("system.settings")?;
            if !matches!(principal.auth_method, AuthMethod::Session) {
                return Err(ArrError::forbidden(
                    "Interactive session authentication is required for CleanUpRecycleBin; use the Marquee web UI",
                ));
            }
        }
        "Backup" | "CheckHealth" | "Housekeeping" => {
            principal.require_permission("system.settings")?;
        }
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
        "ManualImport"
        | "RefreshCollections"
        | "RefreshMovie"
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
    let is_downloaded_scan = matches!(name, "DownloadedMoviesScan" | "DownloadedEpisodesScan");
    let allows_import_mode = is_downloaded_scan || name == "ManualImport";
    if !is_downloaded_scan {
        for field in DOWNLOADED_SCAN_ONLY_FIELDS {
            if *field == "importMode" && allows_import_mode {
                continue;
            }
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

async fn inject_scope_media_types(
    runtime: &AppRuntime,
    scope: ArrScope,
    scoped_library_id: Option<i64>,
    payload: &mut Map<String, Value>,
) -> Result<(), ArrError> {
    if scoped_library_id.is_none()
        && let Some(mts) = resolve_scope_media_types(runtime, scope).await?
    {
        let arr: Vec<String> = mts.into_iter().map(|m| m.as_str().to_string()).collect();
        payload.insert("media_types".to_string(), json!(arr));
    }
    Ok(())
}

pub async fn run_command(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrAuditContext(audit_ctx): ArrAuditContext,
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

    if matches!(scope, ArrScope::Library(_))
        && matches!(
            name,
            "Backup"
                | "Housekeeping"
                | "CleanUpRecycleBin"
                | "RefreshCollections"
                | "RefreshMonitoredDownloads"
                | "RssSync"
        )
    {
        return Err(ArrError::bad_request(format!(
            "Command '{name}' is server-wide and cannot be run on a library-scoped endpoint"
        )));
    }

    let (mut base_payload, scoped_library_id) =
        build_sanitized_command_payload(&runtime, scope, name, body_obj).await?;

    match name {
        "ClearBlocklist" => handle_clear_blocklist_command(&runtime, scope, scoped_library_id).await,
        "CheckHealth" => {
            let checks = runtime.system.health().await?;
            Ok((
                StatusCode::CREATED,
                Json(json!({
                    "id": 0,
                    "name": "CheckHealth",
                    "commandName": "Check Health",
                    "message": format!("Health check completed ({} notice(s))", checks.len()),
                    "status": "completed",
                    "result": "successful",
                })),
            ))
        }
        "ManualImport" => {
            let files = body_obj
                .get("files")
                .and_then(Value::as_array)
                .ok_or_else(|| ArrError::bad_request("ManualImport command requires 'files' array"))?;
            let refs: Vec<&Value> = files.iter().collect();
            let default_mode = body_obj.get("importMode").and_then(Value::as_str);
            let imported = super::manual_import::execute_manual_import_batch(
                &runtime,
                scope,
                audit_ctx,
                &principal,
                refs,
                default_mode,
            )
            .await?;
            Ok((
                StatusCode::CREATED,
                Json(json!({
                    "id": 0,
                    "name": "ManualImport",
                    "commandName": "Manual Import",
                    "message": format!("Imported {} file(s)", imported.len()),
                    "body": { "files": imported },
                    "status": "completed",
                    "result": "successful",
                })),
            ))
        }
        "RefreshCollections" => {
            ensure_command_media_scope(&runtime, scope, scoped_library_id, true, name).await?;
            enqueue_arr_command_job(
                &runtime,
                scope,
                &principal,
                JOB_COLLECTION_SYNC,
                QueueClass::ExternalApi,
                Some("collection_sync".to_string()),
                Value::Object(base_payload),
            )
            .await
        }
        "CleanUpRecycleBin" => {
            if runtime
                .importer
                .get_media_management_config()
                .await?
                .read_only_mode
            {
                return Err(ArrError::forbidden(
                    "Read-Only Safe Mode is enabled; recycle bin cleanup is blocked".to_string(),
                ));
            }
            let (status, resp) = enqueue_arr_command_job(
                &runtime,
                scope,
                &principal,
                JOB_RECYCLE_BIN_CLEANUP,
                QueueClass::DiskIo,
                Some("recycle_bin_cleanup".to_string()),
                Value::Object(base_payload),
            )
            .await?;
            let _ = runtime
                .auth
                .record_audit(
                    Some(principal.user_id),
                    "media_management.recycle_bin_cleanup",
                    None,
                    audit_ctx,
                    Some(json!({ "via": "arr_v3", "job_id": resp.0.get("id") })),
                )
                .await;
            Ok((status, resp))
        }
        "Housekeeping" => {
            enqueue_arr_command_job(
                &runtime,
                scope,
                &principal,
                JOB_HOUSEKEEPING_PRUNING,
                QueueClass::DiskIo,
                Some("housekeeping_pruning".to_string()),
                Value::Object(base_payload),
            )
            .await
        }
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
            handle_sweep_command(
                &runtime,
                scope,
                &principal,
                name,
                base_payload,
                scoped_library_id,
            )
            .await
        }
        "RefreshMovie" | "RescanMovie" | "RefreshSeries" | "RescanSeries" => {
            let is_movie_cmd = matches!(name, "RefreshMovie" | "RescanMovie");
            ensure_command_media_scope(&runtime, scope, scoped_library_id, is_movie_cmd, name)
                .await?;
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
            if matches!(name, "RefreshMovie" | "RefreshSeries") {
                base_payload.insert("refresh_metadata".to_string(), json!(true));
            }
            inject_scope_media_types(&runtime, scope, scoped_library_id, &mut base_payload).await?;
            let dedup_key = Some(untargeted_scan_dedup_key(scope, scoped_library_id));
            enqueue_arr_command_job(
                &runtime,
                scope,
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
                "RescanFolders" => {
                    inject_scope_media_types(&runtime, scope, scoped_library_id, &mut base_payload)
                        .await?;
                    (
                        JOB_LIBRARY_RESCAN,
                        QueueClass::DiskIo,
                        Some(untargeted_scan_dedup_key(scope, scoped_library_id)),
                    )
                }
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
                "Backup" => {
                    // H-2: Non-admin callers with `system.settings` are restricted to config_json
                    // backups so Arr commands cannot trigger full SQLite/PG dumps containing IAM secrets.
                    let can_full_backup = principal.is_effective_admin()
                        && principal.has_permission("system.settings")
                        && principal.has_permission("system.users");
                    let dedup = if !can_full_backup {
                        base_payload.insert("kind".to_string(), json!("config_json"));
                        "config_backup:config_json".to_string()
                    } else {
                        DEDUP_CONFIG_BACKUP.to_string()
                    };
                    (JOB_CONFIG_BACKUP, QueueClass::DiskIo, Some(dedup))
                }
                _ => unreachable!(),
            };
            enqueue_arr_command_job(
                &runtime,
                scope,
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
    ArrRequireCommandRead(principal): ArrRequireCommandRead,
) -> Result<Json<Value>, ArrError> {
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
    ArrRequireCommandRead(principal): ArrRequireCommandRead,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    let job = runtime.jobs.get(JobId::new(id)).await?;
    if !job_visible_in_scope(&job, scope) || !job_visible_to_principal(&job, &principal) {
        return Err(ArrError::not_found(format!("Command {id} not found")));
    }
    Ok(Json(job_to_arr_command(&job)))
}

pub async fn cancel_command(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireAnyCommandPermission(principal): ArrRequireAnyCommandPermission,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    let job = runtime.jobs.get(JobId::new(id)).await?;
    if !job_visible_in_scope(&job, scope) || !job_visible_to_principal(&job, &principal) {
        return Err(ArrError::not_found(format!("Command {id} not found")));
    }
    if is_library_job_kind(&job.kind) {
        principal.require_permission("library.manage")?;
    } else if is_queue_job_kind(&job.kind) {
        principal.require_permission("queue.manage")?;
    } else {
        principal.require_permission("system.settings")?;
    }
    let (job, cancelled_now) = runtime.jobs.cancel_with_outcome(JobId::new(id)).await?;
    if cancelled_now {
        let _ = runtime
            .auth
            .record_audit(
                Some(principal.user_id),
                "jobs.cancelled",
                None,
                audit_ctx,
                Some(json!({ "job_id": id, "kind": job.kind, "via": "arr_v3" })),
            )
            .await;
    }
    Ok(StatusCode::OK)
}
