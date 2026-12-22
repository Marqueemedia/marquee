//! System status, health, diskspace, diagnostics, filesystem browser, backups, dead outbox, and log HTTP routes (`/system/*`, `/logs/*`).
//!
//! Delegates system telemetry, backup creation/restore, dead-outbox replay/dismissal, and log reading
//! to `marquee-core::system`, `marquee-core::settings`, and `marquee-core::auth`.
//! Invariants: `/system/status` requires `library.view`; operational endpoints require `system.settings`;
//! backup restores require `AdminSessionUser` with `system.settings` + `system.users` and reject API keys.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{StatusCode, header},
    response::IntoResponse,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::jobs::DEDUP_CONFIG_BACKUP;
use marquee_core::outbox::DeadOutboxEventView;
use marquee_core::{
    BackupEntryView, BackupRestoreSummary, ChangelogEntry, DiskSpaceView, EnqueueJobRequest,
    FsBrowseResult, FsEntryView, HealthCheckItem, HealthSeverity, JOB_CONFIG_BACKUP, LogFileView,
    LogTailView, SystemDiagnosticsView, SystemStatusView, UpdateCheckView, embedded_changelog,
};
use marquee_domain::{OutboxEventId, QueueClass};

const RESTORE_UPLOAD_BODY_LIMIT_BYTES: usize = 24 * 1024 * 1024;

use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AdminSessionUser, AuthUser, ServerState};
use crate::middleware::{AdminSessionSystemSettingsAndUsers, RequireSystemSettings};
use crate::proxy::RequestContext;
use crate::routes::jobs::AsyncJobAcceptedResponse;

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

#[derive(Debug, Deserialize, IntoParams)]
pub struct UpdateCheckQuery {
    /// Optional branch override to check without saving (defaults to saved `update_branch`).
    pub branch: Option<String>,
    /// Bypass the 5-minute in-memory update check cache when true.
    #[serde(default)]
    pub refresh: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ChangelogEntryDto {
    pub version: String,
    pub date: String,
    pub title: Option<String>,
    pub new: Vec<String>,
    pub improved: Vec<String>,
    pub fixed: Vec<String>,
}

impl From<ChangelogEntry> for ChangelogEntryDto {
    fn from(v: ChangelogEntry) -> Self {
        Self {
            version: v.version,
            date: v.date,
            title: v.title,
            new: v.new,
            improved: v.improved,
            fixed: v.fixed,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ChangelogResponse {
    pub current_version: String,
    pub entries: Vec<ChangelogEntryDto>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UpdateCheckResponse {
    pub branch: String,
    pub current_version: String,
    pub current_sha: Option<String>,
    pub latest_version: Option<String>,
    pub latest_sha: Option<String>,
    pub latest_commit_message: Option<String>,
    pub latest_commit_date: Option<DateTime<Utc>>,
    pub commit_url: Option<String>,
    pub latest_changelog: Option<ChangelogEntryDto>,
    pub update_available: bool,
    pub checked_at: DateTime<Utc>,
    pub error: Option<String>,
}

impl From<UpdateCheckView> for UpdateCheckResponse {
    fn from(v: UpdateCheckView) -> Self {
        Self {
            branch: v.branch,
            current_version: v.current_version,
            current_sha: v.current_sha,
            latest_version: v.latest_version,
            latest_sha: v.latest_sha,
            latest_commit_message: v.latest_commit_message,
            latest_commit_date: v.latest_commit_date,
            commit_url: v.commit_url,
            latest_changelog: v.latest_changelog.map(Into::into),
            update_available: v.update_available,
            checked_at: v.checked_at,
            error: v.error,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateBranchRequest {
    pub branch: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UpdateBranchResponse {
    pub branch: String,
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

#[derive(Debug, Serialize, ToSchema)]
pub struct BackupEntryResponse {
    pub filename: String,
    pub size_bytes: u64,
    pub created_at: DateTime<Utc>,
}

impl From<BackupEntryView> for BackupEntryResponse {
    fn from(v: BackupEntryView) -> Self {
        Self {
            filename: v.filename,
            size_bytes: v.size_bytes,
            created_at: v.created_at,
        }
    }
}

#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct CreateBackupBody {
    pub label: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BackupRestoreResponse {
    pub filename: String,
    pub settings_restored: usize,
}

impl From<BackupRestoreSummary> for BackupRestoreResponse {
    fn from(v: BackupRestoreSummary) -> Self {
        Self {
            filename: v.filename,
            settings_restored: v.settings_restored,
        }
    }
}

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
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "List dead-lettered outbox events", body = [DeadOutboxEventResponse]),
        (status = 403, description = "Missing system.settings permission", body = ErrorEnvelope)
    )
)]
async fn list_dead_outbox(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<DeadOutboxQuery>,
) -> Result<Json<Vec<DeadOutboxEventResponse>>, ApiError> {
    principal.require_permission("system.settings")?;
    let rows = state
        .runtime
        .outbox
        .list_dead_events(q.limit.unwrap_or(100))
        .await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/system/outbox/dead/{id}/replay",
    tag = "System",
    params(("id" = OutboxEventId, Path, description = "Dead outbox event ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Dead outbox event re-queued for delivery", body = DeadOutboxEventResponse),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn replay_dead_outbox(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<DeadOutboxEventResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let replayed = state
        .runtime
        .outbox
        .replay_dead_event(OutboxEventId::new(id))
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
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Dead outbox event dismissed"),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn dismiss_dead_outbox(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("system.settings")?;
    state
        .runtime
        .outbox
        .dismiss_dead_event(OutboxEventId::new(id))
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

#[utoipa::path(
    get,
    path = "/system/backups",
    tag = "System",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "List configuration backup snapshots", body = [BackupEntryResponse]))
)]
async fn list_backups(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<BackupEntryResponse>>, ApiError> {
    principal.require_permission("system.settings")?;
    let rows = state.runtime.system.list_backups().await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/system/backups",
    tag = "System",
    request_body = Option<CreateBackupBody>,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 202, description = "Configuration backup job queued", body = AsyncJobAcceptedResponse))
)]
async fn trigger_backup(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    body: Option<Json<Option<CreateBackupBody>>>,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("system.settings")?;
    let label = body
        .and_then(|Json(opt)| opt)
        .and_then(|b| b.label)
        .map(|raw| {
            if raw.chars().any(|c| c.is_control()) {
                return Err(ApiError::validation(
                    "label",
                    "Backup label must not contain control characters",
                ));
            }
            let trimmed = raw.trim();
            if trimmed.chars().count() > 128 {
                return Err(ApiError::validation(
                    "label",
                    "Backup label must be 128 characters or fewer",
                ));
            }
            Ok::<Option<String>, ApiError>((!trimmed.is_empty()).then(|| trimmed.to_string()))
        })
        .transpose()?
        .flatten();
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_CONFIG_BACKUP.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some(DEDUP_CONFIG_BACKUP.to_string()),
            priority: 5,
            payload: json!({ "label": label }),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "system.backup_created",
            None,
            &ctx,
            json!({ "job_id": enqueued.job_id.as_i64(), "label": label }),
        )
        .await;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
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

async fn reload_runtime_after_restore(state: &ServerState) {
    let _reload_guard = state.general_settings_lock.lock().await;
    if let Ok(Some(general)) = state.runtime.settings.get_general_saved().await {
        state.proxy.reload_from_general(&general);
        if !crate::logging::is_rust_log_overridden() {
            crate::logging::apply_log_level(&general.log_level);
        }
    }
    state.runtime.external_auth.clear_oidc_caches().await;
    state.runtime.auth.sessions().invalidate_all().await;
}

#[utoipa::path(
    post,
    path = "/system/backups/{filename}/restore",
    tag = "System",
    params(("filename" = String, Path, description = "Backup snapshot filename")),
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Backup restored", body = BackupRestoreResponse),
        (status = 403, description = "Requires interactive session with system.settings and system.users", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn restore_backup(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AdminSessionUser(principal): AdminSessionUser,
    Path(filename): Path<String>,
) -> Result<Json<BackupRestoreResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    principal.require_permission("system.users")?;
    let res = state.runtime.system.restore_backup(&filename).await?;
    reload_runtime_after_restore(&state).await;
    state
        .record_audit(
            Some(principal.user_id),
            "system.backup_restored",
            None,
            &ctx,
            json!({ "filename": filename }),
        )
        .await;
    Ok(Json(res.into()))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct RestoreBackupUploadBody {
    pub filename: String,
    pub content: String,
}

#[utoipa::path(
    get,
    path = "/system/backups/{filename}/download",
    tag = "System",
    params(("filename" = String, Path, description = "Backup snapshot filename")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Download backup JSON file", content_type = "application/json", body = Value),
        (status = 400, description = "Invalid backup filename", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn download_backup(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(filename): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    principal.require_permission("system.settings")?;
    let bytes = state.runtime.system.read_backup_bytes(&filename).await?;
    let safe_disp = safe_attachment_disposition(&filename);
    tracing::info!(
        user_id = %principal.user_id,
        filename = %filename,
        size_bytes = bytes.len(),
        "system backup downloaded"
    );
    Ok((
        [
            (header::CONTENT_TYPE, "application/json".to_string()),
            (header::CONTENT_DISPOSITION, safe_disp),
        ],
        bytes,
    ))
}

#[utoipa::path(
    post,
    path = "/system/backups/restore-upload",
    tag = "System",
    request_body = RestoreBackupUploadBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Uploaded backup restored", body = BackupRestoreResponse),
        (status = 400, description = "Invalid backup payload", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive session with system.settings and system.users", body = ErrorEnvelope)
    )
)]
async fn restore_backup_upload(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AdminSessionSystemSettingsAndUsers(principal): AdminSessionSystemSettingsAndUsers,
    Json(body): Json<RestoreBackupUploadBody>,
) -> Result<Json<BackupRestoreResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    principal.require_permission("system.users")?;
    let size_bytes = body.content.len();
    let res = state
        .runtime
        .system
        .restore_backup_bytes(&body.filename, body.content.as_bytes())
        .await?;
    reload_runtime_after_restore(&state).await;
    state
        .record_audit(
            Some(principal.user_id),
            "system.backup_restored",
            None,
            &ctx,
            json!({ "filename": body.filename, "source": "upload", "size_bytes": size_bytes }),
        )
        .await;
    Ok(Json(res.into()))
}

#[utoipa::path(
    delete,
    path = "/system/backups/{filename}",
    tag = "System",
    params(("filename" = String, Path, description = "Backup snapshot filename")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 204, description = "Backup deleted"))
)]
async fn delete_backup(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(filename): Path<String>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("system.settings")?;
    state.runtime.system.delete_backup(&filename).await?;
    state
        .record_audit(
            Some(principal.user_id),
            "system.backup_deleted",
            None,
            &ctx,
            json!({ "filename": filename }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    get,
    path = "/logs/files",
    tag = "Logs",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "List application log files", body = [LogFileResponse]))
)]
async fn list_log_files(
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
async fn tail_logs(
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
async fn download_log_file(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(filename): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    principal.require_permission("system.settings")?;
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

#[utoipa::path(
    get,
    path = "/system/changelog",
    tag = "System",
    security(("CookieAuth" = []), ("ApiKeyAuth" = []), ("BearerAuth" = [])),
    responses(
        (status = 200, description = "Embedded release changelog entries (newest first)", body = ChangelogResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope)
    )
)]
async fn system_changelog(
    AuthUser(_principal): AuthUser,
) -> Result<Json<ChangelogResponse>, ApiError> {
    let entries = embedded_changelog().into_iter().map(Into::into).collect();
    Ok(Json(ChangelogResponse {
        current_version: env!("CARGO_PKG_VERSION").to_string(),
        entries,
    }))
}

#[utoipa::path(
    get,
    path = "/system/update-check",
    tag = "System",
    params(UpdateCheckQuery),
    security(("CookieAuth" = []), ("ApiKeyAuth" = []), ("BearerAuth" = [])),
    responses(
        (status = 200, description = "Version comparison against the configured GitHub branch", body = UpdateCheckResponse),
        (status = 400, description = "Invalid branch name", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn system_update_check(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(_principal): RequireSystemSettings,
    Query(query): Query<UpdateCheckQuery>,
) -> Result<Json<UpdateCheckResponse>, ApiError> {
    let view = state
        .runtime
        .system
        .check_for_updates(query.branch.as_deref(), query.refresh)
        .await?;
    Ok(Json(view.into()))
}

#[utoipa::path(
    put,
    path = "/system/update-branch",
    tag = "System",
    request_body = UpdateBranchRequest,
    security(("CookieAuth" = []), ("ApiKeyAuth" = []), ("BearerAuth" = [])),
    responses(
        (status = 200, description = "Saved update check branch", body = UpdateBranchResponse),
        (status = 400, description = "Invalid branch name", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn save_update_branch(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(_principal): RequireSystemSettings,
    Json(body): Json<UpdateBranchRequest>,
) -> Result<Json<UpdateBranchResponse>, ApiError> {
    let branch = state
        .runtime
        .settings
        .update_update_branch(&body.branch)
        .await?;
    Ok(Json(UpdateBranchResponse { branch }))
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    // Allow up to 24 MiB JSON upload exclusively on the restore-upload endpoint
    // (16 MiB backup JSON + JSON-in-JSON escaping overhead).
    let restore_upload_router = OpenApiRouter::new()
        .routes(routes!(restore_backup_upload))
        .layer(DefaultBodyLimit::max(RESTORE_UPLOAD_BODY_LIMIT_BYTES));

    OpenApiRouter::new()
        .routes(routes!(system_status))
        .routes(routes!(system_health))
        .routes(routes!(system_diskspace))
        .routes(routes!(system_diagnostics))
        .routes(routes!(system_changelog))
        .routes(routes!(system_update_check))
        .routes(routes!(save_update_branch))
        .routes(routes!(list_dead_outbox))
        .routes(routes!(replay_dead_outbox))
        .routes(routes!(dismiss_dead_outbox))
        .routes(routes!(browse_fs))
        .routes(routes!(list_backups, trigger_backup))
        .merge(restore_upload_router)
        .routes(routes!(download_backup))
        .routes(routes!(restore_backup))
        .routes(routes!(delete_backup))
        .routes(routes!(list_log_files))
        .routes(routes!(download_log_file))
        .routes(routes!(tail_logs))
}
