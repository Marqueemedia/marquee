//! Configuration backup listing, creation, download, deletion, and restore HTTP routes (`/system/backups/*`).
//!
//! Delegates validated backup/restore operations to `marquee-core::system` and reloads runtime
//! proxy/auth settings after restores.
//! Invariants: restore endpoints require `AdminSessionSystemSettingsAndUsers` (rejecting API keys);
//! restore-upload enforces a dedicated 24 MiB `DefaultBodyLimit`.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{StatusCode, header},
    response::IntoResponse,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;

use marquee_core::jobs::DEDUP_CONFIG_BACKUP;
use marquee_core::{BackupEntryView, BackupRestoreSummary, EnqueueJobRequest, JOB_CONFIG_BACKUP};
use marquee_domain::QueueClass;

use super::safe_attachment_disposition;
use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{
    AdminSessionSystemSettingsAndUsers, AdminSessionUser, AuthUser, RequireSystemSettings,
    ServerState,
};
use crate::proxy::RequestContext;
use crate::routes::jobs::AsyncJobAcceptedResponse;

pub(super) const RESTORE_UPLOAD_BODY_LIMIT_BYTES: usize = 24 * 1024 * 1024;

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



pub(super) async fn reload_runtime_after_restore(state: &ServerState) {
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
pub(super) async fn restore_backup(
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
pub(super) async fn download_backup(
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
pub(super) async fn restore_backup_upload(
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
pub(super) async fn delete_backup(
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
