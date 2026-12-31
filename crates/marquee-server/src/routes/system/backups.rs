//! Configuration and SQLite database backup listing, creation, streaming download, deletion,
//! live settings restore, and staged SQLite restore HTTP routes (`/system/backups/*`).
//!
//! Delegates validated backup/restore operations to `marquee-core::system` and reloads runtime
//! proxy/auth settings after JSON restores.
//! Invariants: live restore and staged DB restore mutations require interactive web-cookie Admin
//! sessions (`AdminWebSessionSystemSettingsAndUsers`, rejecting API keys and mobile tokens); restore-upload enforces a
//! dedicated 24 MiB `DefaultBodyLimit`; downloads stream directly from disk via `ReaderStream`.

use std::sync::Arc;

use axum::{
    Extension, Json,
    body::Body,
    extract::{Path, State},
    http::{StatusCode, header},
    response::IntoResponse,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_util::io::ReaderStream;
use utoipa::ToSchema;

use marquee_core::jobs::DEDUP_CONFIG_BACKUP;
use marquee_core::{
    BackupEntryView, BackupKind, BackupRestoreSummary, EnqueueJobRequest, JOB_CONFIG_BACKUP,
    StagedDbRestoreView,
};
use marquee_db::DbEngine;
use marquee_domain::QueueClass;

use super::safe_attachment_disposition;
use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{
    AdminSessionSystemSettingsAndUsers, AdminWebSessionSystemSettingsAndUsers, AuthUser,
    RequireSystemSettings, ServerState,
};
use crate::proxy::RequestContext;
use crate::routes::jobs::AsyncJobAcceptedResponse;

pub(super) const RESTORE_UPLOAD_BODY_LIMIT_BYTES: usize = 24 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BackupKindDto {
    ConfigJson,
    SqliteDatabase,
}

impl From<BackupKind> for BackupKindDto {
    fn from(k: BackupKind) -> Self {
        match k {
            BackupKind::ConfigJson => Self::ConfigJson,
            BackupKind::SqliteDatabase => Self::SqliteDatabase,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BackupEntryResponse {
    pub filename: String,
    pub kind: BackupKindDto,
    pub size_bytes: u64,
    pub created_at: DateTime<Utc>,
}

impl From<BackupEntryView> for BackupEntryResponse {
    fn from(v: BackupEntryView) -> Self {
        Self {
            filename: v.filename,
            kind: v.kind.into(),
            size_bytes: v.size_bytes,
            created_at: v.created_at,
        }
    }
}

#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct CreateBackupBody {
    pub label: Option<String>,
    #[serde(default)]
    pub kind: Option<BackupKindDto>,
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
pub struct StagedDbRestoreResponse {
    pub source_filename: String,
    pub staged_at: DateTime<Utc>,
}

impl From<StagedDbRestoreView> for StagedDbRestoreResponse {
    fn from(v: StagedDbRestoreView) -> Self {
        Self {
            source_filename: v.source_filename,
            staged_at: v.staged_at,
        }
    }
}



#[utoipa::path(
    get,
    path = "/system/backups",
    tag = "System",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "List configuration backup snapshots", body = [BackupEntryResponse]))
)]
pub(super) async fn list_backups(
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
pub(super) async fn trigger_backup(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    body: Option<Json<Option<CreateBackupBody>>>,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("system.settings")?;
    let body_inner = body.and_then(|Json(opt)| opt);
    let requested_kind = body_inner.as_ref().and_then(|b| b.kind);
    if requested_kind == Some(BackupKindDto::SqliteDatabase) {
        require_sqlite_backup_admin(&principal, "", Some(BackupKind::SqliteDatabase))?;
        if state.runtime.db.engine() != DbEngine::Sqlite {
            return Err(ApiError::validation(
                "kind",
                "Online SQLite snapshots are only available on SQLite backends; use pg_dump for PostgreSQL",
            ));
        }
    }
    // Non-Admin or non-session callers cannot trigger or prune full SQLite DB backups.
    let is_sqlite_admin = principal.auth_method.is_interactive_session()
        && principal.is_effective_admin()
        && principal.has_permission("system.settings")
        && principal.has_permission("system.users");
    let kind = match requested_kind {
        None if !is_sqlite_admin => Some(BackupKindDto::ConfigJson),
        other => other,
    };
    let label = body_inner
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
    let dedup_key = match kind {
        Some(BackupKindDto::ConfigJson) => format!("{DEDUP_CONFIG_BACKUP}:config_json"),
        Some(BackupKindDto::SqliteDatabase) => format!("{DEDUP_CONFIG_BACKUP}:sqlite_database"),
        None => DEDUP_CONFIG_BACKUP.to_string(),
    };
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_CONFIG_BACKUP.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some(dedup_key),
            priority: 5,
            payload: json!({ "label": label, "kind": kind }),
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
            json!({ "job_id": enqueued.job_id.as_i64(), "label": label, "kind": kind }),
        )
        .await;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}



async fn reload_runtime_after_restore_locked(state: &ServerState) {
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
pub(super) async fn restore_backup(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AdminWebSessionSystemSettingsAndUsers(principal): AdminWebSessionSystemSettingsAndUsers,
    Path(filename): Path<String>,
) -> Result<Json<BackupRestoreResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    principal.require_permission("system.users")?;
    if filename.trim().to_ascii_lowercase().ends_with(".sqlite") {
        return Err(ApiError::validation(
            "filename",
            "SQLite database snapshots cannot be live-restored via this endpoint; use POST /api/v1/system/backups/{filename}/stage-db-restore to stage a safe restore on next restart",
        ));
    }
    let _reload_guard = state.general_settings_lock.lock().await;
    let env_trusted_proxies = state.proxy.snapshot().has_env_trusted_proxies();
    let res = state
        .runtime
        .system
        .restore_backup_for_actor_with_proxy(
            &filename,
            Some(principal.user_id),
            env_trusted_proxies,
        )
        .await?;
    reload_runtime_after_restore_locked(&state).await;
    drop(_reload_guard);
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

#[derive(Deserialize, ToSchema)]
pub struct RestoreBackupUploadBody {
    pub filename: String,
    pub content: String,
}

impl std::fmt::Debug for RestoreBackupUploadBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RestoreBackupUploadBody")
            .field("filename", &self.filename)
            .field("content", &format!("[REDACTED; {} bytes]", self.content.len()))
            .finish()
    }
}

fn require_sqlite_backup_admin(
    principal: &marquee_core::AuthPrincipal,
    filename: &str,
    kind: Option<BackupKind>,
) -> Result<(), ApiError> {
    let is_sqlite = kind == Some(BackupKind::SqliteDatabase)
        || filename.trim().to_ascii_lowercase().ends_with(".sqlite");
    if is_sqlite {
        principal.require_admin_session()?;
        principal.require_permission("system.settings")?;
        principal.require_permission("system.users")?;
    }
    Ok(())
}

#[utoipa::path(
    get,
    path = "/system/backups/{filename}/download",
    tag = "System",
    params(("filename" = String, Path, description = "Backup snapshot filename (.json or .sqlite)")),
    security(("CookieAuth" = [])),
    responses(
        (
            status = 200,
            description = "Stream backup JSON or SQLite snapshot file",
            content(
                (serde_json::Value = "application/json"),
                (Vec<u8> = "application/vnd.sqlite3")
            )
        ),
        (status = 400, description = "Invalid backup filename", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive Admin session with system.settings and system.users", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
pub(super) async fn download_backup(
    State(state): State<Arc<ServerState>>,
    AdminSessionSystemSettingsAndUsers(principal): AdminSessionSystemSettingsAndUsers,
    Path(filename): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    principal.require_permission("system.settings")?;
    principal.require_permission("system.users")?;
    require_sqlite_backup_admin(&principal, &filename, None)?;
    let (file, size_bytes, kind) = state.runtime.system.open_backup_file(&filename).await?;
    require_sqlite_backup_admin(&principal, &filename, Some(kind))?;
    let content_type = match kind {
        BackupKind::ConfigJson => "application/json",
        BackupKind::SqliteDatabase => "application/vnd.sqlite3",
    };
    let safe_disp = safe_attachment_disposition(&filename);
    let stream = ReaderStream::new(file);
    let body = Body::from_stream(stream);
    tracing::info!(
        user_id = %principal.user_id,
        filename = %filename,
        kind = ?kind,
        size_bytes,
        "system backup downloaded"
    );
    Ok((
        [
            (header::CONTENT_TYPE, content_type.to_string()),
            (header::CONTENT_LENGTH, size_bytes.to_string()),
            (header::CONTENT_DISPOSITION, safe_disp),
        ],
        body,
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
pub(super) async fn restore_backup_upload(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AdminWebSessionSystemSettingsAndUsers(principal): AdminWebSessionSystemSettingsAndUsers,
    Json(body): Json<RestoreBackupUploadBody>,
) -> Result<Json<BackupRestoreResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    principal.require_permission("system.users")?;
    let size_bytes = body.content.len();
    let _reload_guard = state.general_settings_lock.lock().await;
    let env_trusted_proxies = state.proxy.snapshot().has_env_trusted_proxies();
    let res = state
        .runtime
        .system
        .restore_backup_bytes_for_actor_with_proxy(
            &body.filename,
            body.content.as_bytes(),
            Some(principal.user_id),
            env_trusted_proxies,
        )
        .await?;
    reload_runtime_after_restore_locked(&state).await;
    drop(_reload_guard);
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
    security(("CookieAuth" = [])),
    responses(
        (status = 204, description = "Backup deleted"),
        (status = 403, description = "Requires interactive session with system.settings (and Admin + system.users for SQLite snapshots)", body = ErrorEnvelope)
    )
)]
pub(super) async fn delete_backup(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    crate::middleware::SessionUser(principal): crate::middleware::SessionUser,
    Path(filename): Path<String>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("system.settings")?;
    require_sqlite_backup_admin(&principal, &filename, None)?;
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
    path = "/system/backups/staged-db-restore",
    tag = "System",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Currently staged SQLite database restore awaiting restart, if any", body = Option<StagedDbRestoreResponse>),
        (status = 403, description = "Missing system.settings permission", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_staged_db_restore(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(_principal): RequireSystemSettings,
) -> Result<Json<Option<StagedDbRestoreResponse>>, ApiError> {
    let staged = state
        .runtime
        .system
        .staged_database_restore()
        .await
        .map(Into::into);
    Ok(Json(staged))
}

#[utoipa::path(
    post,
    path = "/system/backups/{filename}/stage-db-restore",
    tag = "System",
    params(("filename" = String, Path, description = "SQLite database snapshot filename (.sqlite)")),
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "SQLite database snapshot validated and staged for next restart", body = StagedDbRestoreResponse),
        (status = 400, description = "Invalid snapshot or unsupported database backend", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive Admin session with system.settings and system.users", body = ErrorEnvelope),
        (status = 404, description = "Backup snapshot not found", body = ErrorEnvelope)
    )
)]
pub(super) async fn stage_db_restore(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AdminWebSessionSystemSettingsAndUsers(principal): AdminWebSessionSystemSettingsAndUsers,
    Path(filename): Path<String>,
) -> Result<Json<StagedDbRestoreResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    principal.require_permission("system.users")?;
    let staged = state.runtime.system.stage_database_restore(&filename).await?;
    state
        .record_audit(
            Some(principal.user_id),
            "system.database_restore_staged",
            None,
            &ctx,
            json!({
                "filename": staged.source_filename,
                "staged_at": staged.staged_at,
            }),
        )
        .await;
    Ok(Json(staged.into()))
}

#[utoipa::path(
    delete,
    path = "/system/backups/staged-db-restore",
    tag = "System",
    security(("CookieAuth" = [])),
    responses(
        (status = 204, description = "Staged SQLite database restore cancelled"),
        (status = 403, description = "Requires interactive Admin session with system.settings and system.users", body = ErrorEnvelope)
    )
)]
pub(super) async fn cancel_staged_db_restore(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AdminWebSessionSystemSettingsAndUsers(principal): AdminWebSessionSystemSettingsAndUsers,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("system.settings")?;
    principal.require_permission("system.users")?;
    state
        .runtime
        .system
        .cancel_staged_database_restore()
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "system.database_restore_cancelled",
            None,
            &ctx,
            json!({}),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}
