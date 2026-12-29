//! Arr v3 `DownloadedMoviesScan` and `DownloadedEpisodesScan` command handlers.
//!
//! Owns Unpackerr-compatible path-scoped scan validation (`path`, `downloadClientId`, `importMode`),
//! `library.manage` + `library.delete` enforcement, `read_only_mode` blocking, and CDH job enqueueing.
//! Does *not* own search (`search.rs`) or library refresh (`library.rs`) commands.
//! Invariant: rejects relative paths, `..` traversal, and paths outside configured roots.

use std::path::{Component, Path};

use axum::Json;
use axum::http::StatusCode;
use serde_json::{Map, Value, json};

use marquee_core::jobs::{DEDUP_CDH, cdh_path_scan_dedup_key};
use marquee_core::{AppRuntime, AuthPrincipal, JOB_COMPLETED_DOWNLOAD_HANDLING};
use marquee_domain::{LibraryId, MediaType, QueueClass};

use crate::{ArrError, ArrScope};

use super::enqueue_arr_command_job;

const MAX_COMMAND_PATH_LEN: usize = 4096;
const MAX_COMMAND_DOWNLOAD_CLIENT_ID_LEN: usize = 256;

pub(super) async fn handle_downloaded_scan_command(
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
        None | Some(Value::Null) => {
            if matches!(scope, ArrScope::Library(_)) {
                return Err(ArrError::bad_request(format!(
                    "Command '{name}' without 'path' is server-wide and cannot be run on a library-scoped endpoint"
                )));
            }
            None
        }
        Some(v) => {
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
                .ensure_path_within_configured_roots_for_library(
                    principal,
                    scoped_library_id.map(LibraryId::new).or_else(|| scope.library_id()),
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
        scope,
        principal,
        JOB_COMPLETED_DOWNLOAD_HANDLING,
        QueueClass::DiskIo,
        dedup_key,
        Value::Object(base_payload),
    )
    .await
}
