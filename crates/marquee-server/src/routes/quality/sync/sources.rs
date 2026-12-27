//! Quality sync source CRUD, manual sync job trigger, and encrypted GitHub token settings routes.
//!
//! Delegates persistence, job enqueueing, and `SecretString`-backed token storage to
//! `marquee-core::quality::sync` and `marquee-core::jobs`.
//! Invariants: enforces `RequireSystemSettings` before `Path`/`JsonObject` extraction, wraps
//! `github_token` in `SecretString` (redacted `Debug`), rate-limits mutations/triggers, and audits changes.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{EnqueueJobRequest, ProfileSyncSourceView, SaveProfileSyncSourceInput};
use marquee_domain::{ProfileSyncSourceId, QueueClass};

use super::super::{MAX_SELECTED_URLS, default_true, validate_vec_bound};
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{RequireSystemSettings, ServerState};
use crate::proxy::RequestContext;
use crate::routes::jobs::AsyncJobAcceptedResponse;

fn default_branch() -> String {
    "master".to_string()
}

fn default_movie_mt() -> String {
    "movie".to_string()
}

fn default_sync_policy() -> String {
    "overwrite".to_string()
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ProfileSyncSourceResponse {
    pub id: ProfileSyncSourceId,
    pub name: String,
    pub kind: String,
    pub repo_url: String,
    pub branch: String,
    pub media_type: String,
    pub enabled: bool,
    pub selected_profiles: Vec<String>,
    pub last_etag: Option<String>,
    pub sync_policy: String,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub last_status: Option<String>,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<ProfileSyncSourceView> for ProfileSyncSourceResponse {
    fn from(v: ProfileSyncSourceView) -> Self {
        Self {
            id: v.id,
            name: v.name,
            kind: v.kind,
            repo_url: v.repo_url,
            branch: v.branch,
            media_type: v.media_type,
            enabled: v.enabled,
            selected_profiles: v.selected_profiles,
            last_etag: v.last_etag,
            sync_policy: v.sync_policy,
            last_synced_at: v.last_synced_at,
            last_status: v.last_status,
            last_error: v.last_error,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SaveProfileSyncSourceBody {
    pub name: String,
    pub kind: String,
    pub repo_url: String,
    #[serde(default = "default_branch")]
    pub branch: String,
    #[serde(default = "default_movie_mt")]
    pub media_type: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub selected_profiles: Vec<String>,
    #[serde(default = "default_sync_policy")]
    pub sync_policy: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct QualitySyncSettingsResponse {
    pub github_token_configured: bool,
}

#[derive(Deserialize, ToSchema)]
pub struct UpdateQualitySyncSettingsBody {
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub github_token: Option<SecretString>,
    #[serde(default)]
    pub clear_github_token: bool,
}

impl std::fmt::Debug for UpdateQualitySyncSettingsBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateQualitySyncSettingsBody")
            .field(
                "github_token",
                &self.github_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("clear_github_token", &self.clear_github_token)
            .finish()
    }
}

#[utoipa::path(
    get,
    path = "/quality/sync-sources",
    tag = "Quality",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "List profile sync sources", body = [ProfileSyncSourceResponse]),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn list_sync_sources(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(_principal): RequireSystemSettings,
) -> Result<Json<Vec<ProfileSyncSourceResponse>>, ApiError> {
    let rows = state.runtime.quality.list_sync_sources().await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/quality/sync-sources",
    tag = "Quality",
    request_body = SaveProfileSyncSourceBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Sync source created", body = ProfileSyncSourceResponse),
        (status = 400, description = "Invalid sync source payload", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn create_sync_source(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<SaveProfileSyncSourceBody>,
) -> Result<(StatusCode, Json<ProfileSyncSourceResponse>), ApiError> {
    state
        .check_interactive_rate_limit("quality.sync_source_create", principal.user_id)
        .await?;
    validate_vec_bound("selected_profiles", body.selected_profiles.len(), MAX_SELECTED_URLS)?;
    let saved = state
        .runtime
        .quality
        .create_sync_source(SaveProfileSyncSourceInput {
            name: body.name,
            kind: body.kind,
            repo_url: body.repo_url,
            branch: body.branch,
            media_type: body.media_type,
            enabled: body.enabled,
            selected_profiles: body.selected_profiles,
            sync_policy: body.sync_policy,
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "quality.sync_source_created",
            None,
            &ctx,
            json!({
                "sync_source_id": saved.id.as_i64(),
                "name": saved.name,
                "kind": saved.kind,
                "repo_url": saved.repo_url,
            }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(saved.into())))
}

#[utoipa::path(
    patch,
    path = "/quality/sync-sources/{id}",
    tag = "Quality",
    params(("id" = ProfileSyncSourceId, Path, description = "Profile sync source ID")),
    request_body = SaveProfileSyncSourceBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Sync source updated", body = ProfileSyncSourceResponse),
        (status = 400, description = "Invalid sync source payload", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn update_sync_source(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<SaveProfileSyncSourceBody>,
) -> Result<Json<ProfileSyncSourceResponse>, ApiError> {
    state
        .check_interactive_rate_limit("quality.sync_source_update", principal.user_id)
        .await?;
    validate_vec_bound("selected_profiles", body.selected_profiles.len(), MAX_SELECTED_URLS)?;
    let updated = state
        .runtime
        .quality
        .update_sync_source(
            ProfileSyncSourceId::new(id),
            SaveProfileSyncSourceInput {
                name: body.name,
                kind: body.kind,
                repo_url: body.repo_url,
                branch: body.branch,
                media_type: body.media_type,
                enabled: body.enabled,
                selected_profiles: body.selected_profiles,
                sync_policy: body.sync_policy,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "quality.sync_source_updated",
            None,
            &ctx,
            json!({
                "sync_source_id": updated.id.as_i64(),
                "name": updated.name,
                "kind": updated.kind,
                "repo_url": updated.repo_url,
                "enabled": updated.enabled,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/quality/sync-sources/{id}",
    tag = "Quality",
    params(("id" = ProfileSyncSourceId, Path, description = "Profile sync source ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Sync source deleted"),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn delete_sync_source(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state
        .check_interactive_rate_limit("quality.sync_source_delete", principal.user_id)
        .await?;
    state
        .runtime
        .quality
        .delete_sync_source(ProfileSyncSourceId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "quality.sync_source_deleted",
            None,
            &ctx,
            json!({ "sync_source_id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/quality/sync-sources/{id}/run",
    tag = "Quality",
    params(("id" = ProfileSyncSourceId, Path, description = "Profile sync source ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 202, description = "Profile sync job queued", body = AsyncJobAcceptedResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn run_sync_source(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    state
        .check_ops_rate_limit("quality.sync_source_run", principal.user_id)
        .await?;
    let source_id = ProfileSyncSourceId::new(id);
    let _ = state.runtime.quality.get_sync_source(source_id).await?;
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: "profile_sync".to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some(format!("profile_sync:{id}")),
            priority: 5,
            payload: json!({ "sync_source_id": source_id }),
            max_attempts: 2,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "quality.sync_source_triggered",
            None,
            &ctx,
            json!({ "sync_source_id": id, "job_id": enqueued.job_id.as_i64() }),
        )
        .await;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

#[utoipa::path(
    get,
    path = "/quality/sync-settings",
    tag = "Quality",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Quality sync settings (e.g. GitHub token configured status)", body = QualitySyncSettingsResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn get_sync_settings(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(_principal): RequireSystemSettings,
) -> Result<Json<QualitySyncSettingsResponse>, ApiError> {
    let github_token_configured = state.runtime.quality.has_quality_github_token().await?;
    Ok(Json(QualitySyncSettingsResponse {
        github_token_configured,
    }))
}

#[utoipa::path(
    put,
    path = "/quality/sync-settings",
    tag = "Quality",
    request_body = UpdateQualitySyncSettingsBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Updated quality sync settings", body = QualitySyncSettingsResponse),
        (status = 400, description = "Invalid quality sync settings payload", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn update_sync_settings(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<UpdateQualitySyncSettingsBody>,
) -> Result<Json<QualitySyncSettingsResponse>, ApiError> {
    state
        .check_interactive_rate_limit("quality.sync_settings_update", principal.user_id)
        .await?;
    let configured = if body.clear_github_token {
        state.runtime.quality.set_quality_github_token(None).await?
    } else if let Some(ref token) = body.github_token {
        state
            .runtime
            .quality
            .set_quality_github_token(Some(token))
            .await?
    } else {
        state.runtime.quality.has_quality_github_token().await?
    };
    state
        .record_audit(
            Some(principal.user_id),
            "quality.sync_settings_updated",
            None,
            &ctx,
            json!({ "github_token_configured": configured }),
        )
        .await;
    Ok(Json(QualitySyncSettingsResponse {
        github_token_configured: configured,
    }))
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_sync_sources, create_sync_source))
        .routes(routes!(update_sync_source, delete_sync_source))
        .routes(routes!(run_sync_source))
        .routes(routes!(get_sync_settings, update_sync_settings))
}
