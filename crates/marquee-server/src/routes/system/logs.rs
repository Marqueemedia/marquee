//! System log file listing, tailing, and download HTTP routes (`/logs/*`).
//!
//! Delegates capability-confined log file reads to `marquee-core::system`.
//! Invariants: all log endpoints require `system.settings` and emit sanitized attachment filenames.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::header,
    response::IntoResponse,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use marquee_core::{LogFileView, LogTailView};

use super::safe_attachment_disposition;
use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AuthUser, ServerState};

#[derive(Debug, Serialize, ToSchema)]
pub struct LogFileResponse {
    pub filename: String,
    pub size_bytes: u64,
    pub modified_at: DateTime<Utc>,
}

impl From<LogFileView> for LogFileResponse {
    fn from(v: LogFileView) -> Self {
        Self {
            filename: v.filename,
            size_bytes: v.size_bytes,
            modified_at: v.modified_at,
        }
    }
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct LogTailQuery {
    pub filename: Option<String>,
    pub lines: Option<usize>,
    pub level: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct LogTailResponse {
    pub filename: Option<String>,
    pub lines: Vec<String>,
    pub total_matched: usize,
}

impl From<LogTailView> for LogTailResponse {
    fn from(v: LogTailView) -> Self {
        Self {
            filename: v.filename,
            lines: v.lines,
            total_matched: v.total_matched,
        }
    }
}

#[utoipa::path(
    get,
    path = "/logs/files",
    tag = "Logs",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "List application log files", body = [LogFileResponse]))
)]
pub(super) async fn list_log_files(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<LogFileResponse>>, ApiError> {
    principal.require_permission("system.settings")?;
    let files = state.runtime.system.list_log_files().await?;
    Ok(Json(files.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    get,
    path = "/logs/tail",
    tag = "Logs",
    params(LogTailQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Tail secret-redacted log lines", body = LogTailResponse))
)]
pub(super) async fn tail_logs(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<LogTailQuery>,
) -> Result<Json<LogTailResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let res = state
        .runtime
        .system
        .tail_logs(
            q.filename.as_deref(),
            q.lines.unwrap_or(200),
            q.level.as_deref(),
        )
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    get,
    path = "/logs/files/{filename}/download",
    tag = "Logs",
    params(("filename" = String, Path, description = "Log filename")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Download secret-redacted log file", content_type = "text/plain", body = String),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
pub(super) async fn download_log_file(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(filename): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    principal.require_permission("system.settings")?;
    state
        .check_ops_rate_limit("logs.download", principal.user_id)
        .await?;
    let bytes = state.runtime.system.read_log_file_redacted(&filename).await?;
    // Serve log downloads with a `.txt` extension so iOS Safari and Android Chrome
    // consistently download and open them as plain text instead of rejecting `.log`.
    let download_name = if let Some(stem) = filename
        .strip_suffix(".log")
        .or_else(|| filename.strip_suffix(".json"))
    {
        format!("{stem}.txt")
    } else if filename.ends_with(".txt") {
        filename.clone()
    } else {
        format!("{filename}.txt")
    };
    let safe_disp = safe_attachment_disposition(&download_name);
    tracing::info!(
        user_id = %principal.user_id,
        filename = %filename,
        size_bytes = bytes.len(),
        "application log file downloaded"
    );
    Ok((
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8".to_string()),
            (header::CONTENT_DISPOSITION, safe_disp),
        ],
        bytes,
    ))
}

