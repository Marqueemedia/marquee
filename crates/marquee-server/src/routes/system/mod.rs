//! System status, health, diskspace, diagnostics, filesystem browser, and dead-outbox HTTP routes (`/system/*`).
//!
//! Coordinates `router()` and owns core system telemetry/outbox/browse handlers. Delegates
//! artwork cache routes to `system::artwork`, backup/restore routes to `system::backups`,
//! log routes to `system::logs`, and changelog/update routes to `system::updates`.
//! Invariants: `/system/status` requires `library.view`; dead-outbox endpoints require an
//! interactive `SessionSystemSettings` session (plus `system.users` for email/invite topics);
//! other operational endpoints require `system.settings`.

mod arr_migration;
mod artwork;
mod backups;
mod logs;
mod updates;

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::outbox::DeadOutboxEventView;
use marquee_core::{
    DiskSpaceView, FsBrowseResult, FsEntryView, HealthCheckItem, HealthSeverity,
    SystemDiagnosticsView, SystemStatusView,
};
use marquee_domain::OutboxEventId;

use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AuthUser, ServerState, SessionSystemSettings};
use crate::proxy::RequestContext;

pub use self::artwork::{ArtworkCacheClearResponse, ArtworkCacheStatsResponse};
pub use self::backups::{
    BackupEntryResponse, BackupKindDto, BackupRestoreResponse, CreateBackupBody,
    RestoreBackupUploadBody, StagedDbRestoreResponse,
};
pub use self::logs::{LogFileResponse, LogTailQuery, LogTailResponse};
pub use self::updates::{
    ChangelogEntryDto, ChangelogResponse, UpdateBranchRequest, UpdateBranchResponse,
    UpdateCheckQuery, UpdateCheckResponse,
};

#[derive(Debug, Serialize, ToSchema)]
pub struct SystemStatusResponse {
    pub version: String,
    pub git_sha: Option<String>,
    pub git_branch: Option<String>,
    pub os: String,
    pub arch: String,
    pub database_backend: String,
    pub started_at: DateTime<Utc>,
    pub uptime_seconds: i64,
    pub ffprobe_available: bool,
    pub secret_key_source: String,
    pub config_dir: String,
}

impl From<SystemStatusView> for SystemStatusResponse {
    fn from(v: SystemStatusView) -> Self {
        Self {
            version: v.version,
            git_sha: v.git_sha,
            git_branch: v.git_branch,
            os: v.os,
            arch: v.arch,
            database_backend: v.database_backend,
            started_at: v.started_at,
            uptime_seconds: v.uptime_seconds,
            ffprobe_available: v.ffprobe_available,
            secret_key_source: v.secret_key_source,
            config_dir: v.config_dir,
        }
    }
}


#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HealthSeverityDto {
    Ok,
    Warning,
    Error,
}

impl From<HealthSeverity> for HealthSeverityDto {
    fn from(s: HealthSeverity) -> Self {
        match s {
            HealthSeverity::Ok => Self::Ok,
            HealthSeverity::Warning => Self::Warning,
            HealthSeverity::Error => Self::Error,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct HealthCheckResponse {
    pub source: String,
    pub severity: HealthSeverityDto,
    pub message: String,
}

impl From<HealthCheckItem> for HealthCheckResponse {
    fn from(v: HealthCheckItem) -> Self {
        Self {
            source: v.source,
            severity: v.severity.into(),
            message: v.message,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DiskSpaceResponse {
    pub path: String,
    pub label: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub used_bytes: u64,
}

impl From<DiskSpaceView> for DiskSpaceResponse {
    fn from(v: DiskSpaceView) -> Self {
        Self {
            path: v.path,
            label: v.label,
            total_bytes: v.total_bytes,
            free_bytes: v.free_bytes,
            used_bytes: v.used_bytes,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SystemDiagnosticsResponse {
    pub database_backend: String,
    pub libraries: u64,
    pub media_items: u64,
    pub version_targets: u64,
    pub media_files: u64,
    pub download_clients: u64,
    pub indexers: u64,
    pub tracked_downloads: u64,
    pub active_sessions: u64,
    pub jobs_queued: u64,
    pub jobs_running: u64,
    pub jobs_failed: u64,
    pub outbox_pending: u64,
    pub outbox_dead: u64,
}

impl From<SystemDiagnosticsView> for SystemDiagnosticsResponse {
    fn from(v: SystemDiagnosticsView) -> Self {
        Self {
            database_backend: v.database_backend,
            libraries: v.libraries,
            media_items: v.media_items,
            version_targets: v.version_targets,
            media_files: v.media_files,
            download_clients: v.download_clients,
            indexers: v.indexers,
            tracked_downloads: v.tracked_downloads,
            active_sessions: v.active_sessions,
            jobs_queued: v.jobs_queued,
            jobs_running: v.jobs_running,
            jobs_failed: v.jobs_failed,
            outbox_pending: v.outbox_pending,
            outbox_dead: v.outbox_dead,
        }
    }
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct FsBrowseQuery {
    pub path: Option<String>,
    #[serde(default)]
    pub include_files: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct FsEntryResponse {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size_bytes: Option<u64>,
    pub modified_at: Option<DateTime<Utc>>,
}

impl From<FsEntryView> for FsEntryResponse {
    fn from(v: FsEntryView) -> Self {
        Self {
            name: v.name,
            path: v.path,
            is_dir: v.is_dir,
            size_bytes: v.size_bytes,
            modified_at: v.modified_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct FsBrowseResponse {
    pub path: String,
    pub parent: Option<String>,
    pub entries: Vec<FsEntryResponse>,
}

impl From<FsBrowseResult> for FsBrowseResponse {
    fn from(v: FsBrowseResult) -> Self {
        Self {
            path: v.path,
            parent: v.parent,
            entries: v.entries.into_iter().map(Into::into).collect(),
        }
    }
}


#[derive(Debug, Deserialize, IntoParams)]
pub struct DeadOutboxQuery {
    pub limit: Option<u64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DeadOutboxEventResponse {
    pub id: OutboxEventId,
    pub topic: String,
    pub dedup_key: Option<String>,
    pub payload: Value,
    pub attempts: i32,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub next_attempt_at: DateTime<Utc>,
}

impl From<DeadOutboxEventView> for DeadOutboxEventResponse {
    fn from(v: DeadOutboxEventView) -> Self {
        Self {
            id: v.id,
            topic: v.topic,
            dedup_key: v.dedup_key,
            payload: v.payload,
            attempts: v.attempts,
            last_error: v.last_error,
            created_at: v.created_at,
            next_attempt_at: v.next_attempt_at,
        }
    }
}

#[utoipa::path(
    get,
    path = "/system/outbox/dead",
    tag = "System",
    params(DeadOutboxQuery),
    security(("CookieAuth" = []), ("BearerAuth" = [])),
    responses(
        (status = 200, description = "List dead-lettered outbox events", body = [DeadOutboxEventResponse]),
        (status = 403, description = "Missing interactive system.settings session", body = ErrorEnvelope)
    )
)]
async fn list_dead_outbox(
    State(state): State<Arc<ServerState>>,
    SessionSystemSettings(principal): SessionSystemSettings,
    Query(q): Query<DeadOutboxQuery>,
) -> Result<Json<Vec<DeadOutboxEventResponse>>, ApiError> {
    let allow_user_topics = principal.has_permission("system.users");
    let rows = state
        .runtime
        .outbox
        .list_dead_events(q.limit.unwrap_or(100), allow_user_topics)
        .await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/system/outbox/dead/{id}/replay",
    tag = "System",
    params(("id" = OutboxEventId, Path, description = "Dead outbox event ID")),
    security(("CookieAuth" = []), ("BearerAuth" = [])),
    responses(
        (status = 200, description = "Dead outbox event re-queued for delivery", body = DeadOutboxEventResponse),
        (status = 403, description = "Missing interactive system.settings session or system.users for email/invite topics", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
async fn replay_dead_outbox(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionSystemSettings(principal): SessionSystemSettings,
    Path(id): Path<i64>,
) -> Result<Json<DeadOutboxEventResponse>, ApiError> {
    state
        .check_ops_rate_limit("system.outbox_replay", principal.user_id)
        .await?;
    let allow_user_topics = principal.has_permission("system.users");
    let replayed = state
        .runtime
        .outbox
        .replay_dead_event(OutboxEventId::new(id), allow_user_topics)
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "system.outbox_replayed",
            None,
            &ctx,
            json!({ "outbox_event_id": id, "topic": replayed.topic }),
        )
        .await;
    Ok(Json(replayed.into()))
}

#[utoipa::path(
    delete,
    path = "/system/outbox/dead/{id}",
    tag = "System",
    params(("id" = OutboxEventId, Path, description = "Dead outbox event ID")),
    security(("CookieAuth" = []), ("BearerAuth" = [])),
    responses(
        (status = 204, description = "Dead outbox event dismissed"),
        (status = 403, description = "Missing interactive system.settings session or system.users for email/invite topics", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn dismiss_dead_outbox(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionSystemSettings(principal): SessionSystemSettings,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let allow_user_topics = principal.has_permission("system.users");
    state
        .runtime
        .outbox
        .dismiss_dead_event(OutboxEventId::new(id), allow_user_topics)
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "system.outbox_dismissed",
            None,
            &ctx,
            json!({ "outbox_event_id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    get,
    path = "/system/status",
    tag = "System",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "System runtime status", body = SystemStatusResponse))
)]
async fn system_status(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<SystemStatusResponse>, ApiError> {
    principal.require_permission("library.view")?;
    let mut st: SystemStatusResponse = state.runtime.system.status().await.into();
    if !principal.has_permission("system.settings") {
        st.config_dir = String::new();
        st.secret_key_source = "restricted".to_string();
    }
    Ok(Json(st))
}

#[utoipa::path(
    get,
    path = "/system/health",
    tag = "System",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "System health check items", body = [HealthCheckResponse]),
        (status = 403, description = "Missing system.settings permission", body = ErrorEnvelope)
    )
)]
async fn system_health(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<HealthCheckResponse>>, ApiError> {
    principal.require_permission("system.settings")?;
    let checks = state.runtime.system.health().await?;
    Ok(Json(checks.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    get,
    path = "/system/diskspace",
    tag = "System",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Disk space for configured root folders and data dir", body = [DiskSpaceResponse]))
)]
async fn system_diskspace(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<DiskSpaceResponse>>, ApiError> {
    principal.require_permission("system.settings")?;
    let disks = state.runtime.system.diskspace().await?;
    Ok(Json(disks.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    get,
    path = "/system/diagnostics",
    tag = "System",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "System entity counts and runtime diagnostics", body = SystemDiagnosticsResponse))
)]
async fn system_diagnostics(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<SystemDiagnosticsResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let diag = state.runtime.system.diagnostics().await?;
    Ok(Json(diag.into()))
}

#[utoipa::path(
    get,
    path = "/system/fs/browse",
    tag = "System",
    params(FsBrowseQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Filesystem directory browser", body = FsBrowseResponse))
)]
async fn browse_fs(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<FsBrowseQuery>,
) -> Result<Json<FsBrowseResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let res = state
        .runtime
        .system
        .browse_fs(q.path.as_deref(), q.include_files)
        .await?;
    Ok(Json(res.into()))
}

fn safe_attachment_disposition(filename: &str) -> String {
    let cleaned: String = filename
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .collect();
    let safe_name = if cleaned.is_empty() {
        "download".to_string()
    } else {
        cleaned
    };
    format!("attachment; filename=\"{safe_name}\"")
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    // Allow up to 24 MiB JSON upload exclusively on the restore-upload endpoint
    // (16 MiB backup JSON + JSON-in-JSON escaping overhead).
    let restore_upload_router = OpenApiRouter::new()
        .routes(routes!(backups::restore_backup_upload))
        .layer(DefaultBodyLimit::max(backups::RESTORE_UPLOAD_BODY_LIMIT_BYTES));

    OpenApiRouter::new()
        .routes(routes!(system_status))
        .routes(routes!(system_health))
        .routes(routes!(system_diskspace))
        .routes(routes!(system_diagnostics))
        .routes(routes!(updates::system_changelog))
        .routes(routes!(updates::system_update_check))
        .routes(routes!(updates::save_update_branch))
        .routes(routes!(list_dead_outbox))
        .routes(routes!(replay_dead_outbox))
        .routes(routes!(dismiss_dead_outbox))
        .routes(routes!(browse_fs))
        .routes(routes!(backups::list_backups, backups::trigger_backup))
        .routes(routes!(
            backups::get_staged_db_restore,
            backups::cancel_staged_db_restore
        ))
        .merge(restore_upload_router)
        .routes(routes!(backups::download_backup))
        .routes(routes!(backups::restore_backup))
        .routes(routes!(backups::stage_db_restore))
        .routes(routes!(backups::delete_backup))
        .routes(routes!(arr_migration::inspect_arr_source))
        .routes(routes!(arr_migration::preview_arr_migration))
        .routes(routes!(arr_migration::start_arr_migration))
        .routes(routes!(logs::list_log_files))
        .routes(routes!(logs::download_log_file))
        .routes(routes!(logs::tail_logs))
        .merge(artwork::router())
}
