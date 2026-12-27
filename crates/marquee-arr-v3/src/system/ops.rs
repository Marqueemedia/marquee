//! Arr v3 operational endpoints (`/system/task`, `/system/backup`, `/log`, `/update`, `/filesystem`).
//!
//! Owns translating `marquee-core` job schedules, backups, redacted logs, embedded changelog
//! updates, and filesystem directory listings into Radarr/Sonarr v3 DTOs.
//! Does *not* perform outbound HTTP calls or mutate system state (all endpoints are read-only `GET`).
//! Invariant: every handler places `ArrRequireSystemSettings` before path/query extractors so
//! unauthorized callers receive `403` before parameter parsing.

use std::path::{Component, Path};

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::DateTime;

use marquee_core::{JobScheduleView, embedded_changelog};

use super::*;
use crate::activity::arr_page_response;
use crate::media::{arr_scope_prefix_with_base, extract_public_base_path};
use crate::{ArrFilenamePath, ArrRequireSystemSettings, scope_is_sonarr};

const MAX_FS_TYPE_PATH_LEN: usize = 4096;

fn format_task_duration(ms: Option<i64>) -> String {
    let total_secs = ms.unwrap_or(0).max(0) / 1000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    format!("{hours:02}:{mins:02}:{secs:02}")
}

fn snake_to_pascal(raw: &str) -> String {
    raw.split('_')
        .filter(|p| !p.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect()
}

fn snake_to_display(raw: &str) -> String {
    raw.split('_')
        .filter(|p| !p.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn task_name_for_schedule(task_key: &str, is_sonarr: bool) -> (String, String) {
    match task_key {
        "rss_sync" => ("RSS Sync".to_string(), "RssSync".to_string()),
        "refresh_metadata" => {
            if is_sonarr {
                ("Refresh Series".to_string(), "RefreshSeries".to_string())
            } else {
                ("Refresh Movie".to_string(), "RefreshMovie".to_string())
            }
        }
        "cleanup_recycle_bin" => (
            "Clean Up Recycle Bin".to_string(),
            "CleanUpRecycleBin".to_string(),
        ),
        "housekeeping_pruning" => ("Housekeeping".to_string(), "Housekeeping".to_string()),
        "backup_scheduled" => ("Backup".to_string(), "Backup".to_string()),
        "collection_sync" => (
            "Refresh Collections".to_string(),
            "RefreshCollections".to_string(),
        ),
        "health_check" => ("Check Health".to_string(), "CheckHealth".to_string()),
        other => (snake_to_display(other), snake_to_pascal(other)),
    }
}

fn schedule_to_arr_json(idx: usize, s: &JobScheduleView, is_sonarr: bool) -> Value {
    let (name, task_name) = task_name_for_schedule(&s.task_key, is_sonarr);
    let interval_mins = ((i64::from(s.interval_secs.max(0)) + 59) / 60).max(1);
    let last_exec = s.last_run_at.unwrap_or(s.next_run_at);
    json!({
        "id": (idx as i64) + 1,
        "name": name,
        "taskName": task_name,
        "interval": interval_mins,
        "lastExecution": last_exec,
        "lastStartTime": last_exec,
        "nextExecution": s.next_run_at,
        "lastDuration": format_task_duration(s.last_duration_ms),
    })
}

/// `GET /system/task`
pub async fn list_tasks(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
) -> Result<Json<Value>, ArrError> {
    let is_sonarr = scope_is_sonarr(&runtime, scope).await?;
    let schedules = runtime.jobs.list_schedules().await?;
    let items: Vec<Value> = schedules
        .iter()
        .enumerate()
        .map(|(idx, s)| schedule_to_arr_json(idx, s, is_sonarr))
        .collect();
    Ok(Json(Value::Array(items)))
}

/// `GET /system/task/{id}`
pub async fn get_task(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    let is_sonarr = scope_is_sonarr(&runtime, scope).await?;
    let schedules = runtime.jobs.list_schedules().await?;
    if id <= 0 {
        return Err(ArrError::not_found(format!("Task {id} not found")));
    }
    let idx = (id - 1) as usize;
    let Some(sched) = schedules.get(idx) else {
        return Err(ArrError::not_found(format!("Task {id} not found")));
    };
    Ok(Json(schedule_to_arr_json(idx, sched, is_sonarr)))
}

/// `GET /system/backup`
pub async fn list_backups(
    State(runtime): State<Arc<AppRuntime>>,
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
) -> Result<Json<Value>, ArrError> {
    let backups = runtime.system.list_backups().await?;
    let items: Vec<Value> = backups
        .into_iter()
        .enumerate()
        .map(|(idx, b)| {
            let kind = serde_json::to_value(b.kind)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_else(|| "manual".to_string());
            json!({
                "id": (idx as i64) + 1,
                "name": b.filename,
                "path": format!("/backup/{}", b.filename),
                "type": kind,
                "size": b.size_bytes,
                "time": b.created_at,
            })
        })
        .collect();
    Ok(Json(Value::Array(items)))
}

fn parse_log_line(idx: usize, raw: &str) -> Value {
    let trimmed = raw.trim();
    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(trimmed) {
        let time = obj
            .get("timestamp")
            .or_else(|| obj.get("time"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let level = obj
            .get("level")
            .and_then(Value::as_str)
            .unwrap_or("info")
            .to_ascii_lowercase();
        let logger = obj
            .get("target")
            .or_else(|| obj.get("logger"))
            .and_then(Value::as_str)
            .unwrap_or("marquee")
            .to_string();
        let message = obj
            .get("fields")
            .and_then(|f| f.get("message"))
            .or_else(|| obj.get("message"))
            .and_then(Value::as_str)
            .unwrap_or(trimmed)
            .to_string();
        return json!({
            "id": (idx as i64) + 1,
            "time": time,
            "level": level,
            "logger": logger,
            "message": message,
        });
    }

    // Best-effort plain-text tracing format: `<ts>  <LEVEL> <target>: <message>`
    let mut parts = trimmed.splitn(3, char::is_whitespace);
    let first = parts.next().unwrap_or("");
    let is_iso_ts = DateTime::parse_from_rfc3339(first).is_ok();
    if is_iso_ts {
        let rest = trimmed[first.len()..].trim_start();
        let mut rparts = rest.splitn(2, char::is_whitespace);
        let maybe_level = rparts.next().unwrap_or("info");
        let after_level = rparts.next().unwrap_or("").trim_start();
        let (logger, message) = match after_level.split_once(": ") {
            Some((l, m)) => (l.trim().to_string(), m.to_string()),
            None => ("marquee".to_string(), after_level.to_string()),
        };
        return json!({
            "id": (idx as i64) + 1,
            "time": first,
            "level": maybe_level.to_ascii_lowercase(),
            "logger": logger,
            "message": message,
        });
    }

    json!({
        "id": (idx as i64) + 1,
        "time": "",
        "level": "info",
        "logger": "marquee",
        "message": trimmed,
    })
}

/// `GET /log`
pub async fn list_logs(
    State(runtime): State<Arc<AppRuntime>>,
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    let tail = runtime
        .system
        .tail_logs(None, 500, q.get_non_empty_str("level"))
        .await?;
    let mut records: Vec<Value> = tail
        .lines
        .iter()
        .enumerate()
        .map(|(idx, line)| parse_log_line(idx, line))
        .collect();

    let key = q
        .sort_key()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_else(|| "time".to_string());
    let asc = matches!(
        q.sort_direction()
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("ascending" | "asc")
    );
    records.sort_by(|a, b| {
        let ord = match key.as_str() {
            "level" => a
                .get("level")
                .and_then(Value::as_str)
                .unwrap_or("")
                .cmp(b.get("level").and_then(Value::as_str).unwrap_or("")),
            "logger" => a
                .get("logger")
                .and_then(Value::as_str)
                .unwrap_or("")
                .cmp(b.get("logger").and_then(Value::as_str).unwrap_or("")),
            "message" => a
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("")
                .cmp(b.get("message").and_then(Value::as_str).unwrap_or("")),
            "id" => a
                .get("id")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .cmp(&b.get("id").and_then(Value::as_i64).unwrap_or(0)),
            _ => a
                .get("time")
                .and_then(Value::as_str)
                .unwrap_or("")
                .cmp(b.get("time").and_then(Value::as_str).unwrap_or("")),
        };
        if asc { ord } else { ord.reverse() }
    });

    let total = records.len() as u64;
    let page = q.page().unwrap_or(1).max(1);
    let page_size = q.page_size().unwrap_or(50).clamp(1, 200);
    let offset = usize::try_from((page - 1).saturating_mul(page_size)).unwrap_or(usize::MAX);
    let slice: Vec<Value> = records
        .into_iter()
        .skip(offset)
        .take(page_size as usize)
        .collect();
    Ok(Json(arr_page_response(
        &q,
        page,
        page_size,
        "time",
        "descending",
        total,
        slice,
    )))
}

/// `GET /log/file`
pub async fn list_log_files(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
) -> Result<Json<Value>, ArrError> {
    let base_path = runtime
        .settings
        .get_general()
        .await
        .map(|g| extract_public_base_path(&g.public_url))
        .unwrap_or_default();
    let prefix = arr_scope_prefix_with_base(scope, &base_path);
    let files = runtime.system.list_log_files().await?;
    let items: Vec<Value> = files
        .into_iter()
        .enumerate()
        .map(|(idx, f)| {
            let url = format!("{prefix}/api/v3/log/file/{}", f.filename);
            json!({
                "id": (idx as i64) + 1,
                "filename": f.filename,
                "lastWriteTime": f.modified_at,
                "contentsUrl": url,
                "downloadUrl": url,
            })
        })
        .collect();
    Ok(Json(Value::Array(items)))
}

/// `GET /log/file/{filename}`
pub async fn get_log_file(
    State(runtime): State<Arc<AppRuntime>>,
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
    ArrFilenamePath(filename): ArrFilenamePath,
) -> Result<Response, ArrError> {
    let bytes = runtime.system.read_log_file_redacted(&filename).await?;
    let mut resp = (StatusCode::OK, bytes).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    resp.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok(resp)
}

/// `GET /update` — strictly local update history from embedded changelog (zero outbound HTTP).
pub async fn list_updates(
    State(runtime): State<Arc<AppRuntime>>,
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
) -> Result<Json<Value>, ArrError> {
    let status = runtime.system.status().await;
    let changelog = embedded_changelog();
    if changelog.is_empty() {
        return Ok(Json(json!([{
            "version": status.version,
            "branch": "main",
            "releaseDate": status.started_at,
            "fileName": "",
            "url": "",
            "installed": true,
            "installedOn": status.started_at,
            "installable": false,
            "latest": true,
            "changes": { "new": [], "fixed": [] },
            "hash": "",
        }])));
    }
    let items: Vec<Value> = changelog
        .into_iter()
        .enumerate()
        .map(|(idx, entry)| {
            let release_date = format!("{}T00:00:00Z", entry.date);
            let mut new_items = entry.new;
            new_items.extend(entry.improved);
            json!({
                "version": entry.version,
                "branch": "main",
                "releaseDate": release_date,
                "fileName": "",
                "url": "",
                "installed": idx == 0,
                "installedOn": if idx == 0 { Some(status.started_at) } else { None },
                "installable": false,
                "latest": idx == 0,
                "changes": {
                    "new": new_items,
                    "fixed": entry.fixed,
                },
                "hash": "",
            })
        })
        .collect();
    Ok(Json(Value::Array(items)))
}

/// `GET /filesystem`
pub async fn browse_filesystem(
    State(runtime): State<Arc<AppRuntime>>,
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    let include_files = q.get_bool("includeFiles").unwrap_or(false);
    let res = runtime
        .system
        .browse_fs(q.get_non_empty_str("path"), include_files)
        .await?;
    let mut directories = Vec::new();
    let mut files = Vec::new();
    for entry in res.entries {
        if entry.is_dir {
            directories.push(json!({
                "type": "folder",
                "name": entry.name,
                "path": entry.path,
                "lastModified": entry.modified_at,
            }));
        } else {
            files.push(json!({
                "type": "file",
                "name": entry.name,
                "path": entry.path,
                "size": entry.size_bytes.unwrap_or(0),
                "lastModified": entry.modified_at,
            }));
        }
    }
    Ok(Json(json!({
        "parent": res.parent,
        "directories": directories,
        "files": files,
    })))
}

/// `GET /filesystem/type`
pub async fn filesystem_type(
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    let raw = q
        .get_non_empty_str("path")
        .ok_or_else(|| ArrError::bad_request("Query parameter 'path' is required"))?;
    if raw.chars().count() > MAX_FS_TYPE_PATH_LEN || raw.chars().any(char::is_control) {
        return Err(ArrError::bad_request("Invalid 'path' query parameter"));
    }
    let path = Path::new(raw);
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(ArrError::bad_request(
            "path must be an absolute path without '..' components",
        ));
    }
    let path_buf = path.to_path_buf();
    let meta = tokio::task::spawn_blocking(move || std::fs::metadata(&path_buf))
        .await
        .map_err(|e| ArrError::internal(format!("filesystem_type join failed: {e}")))?;
    match meta {
        Ok(m) => {
            let kind = if m.is_dir() { "folder" } else { "file" };
            Ok(Json(json!({ "type": kind })))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            Err(ArrError::not_found(format!("Path '{raw}' not found")))
        }
        Err(err) => Err(ArrError::bad_request(format!("Cannot inspect path: {err}"))),
    }
}
