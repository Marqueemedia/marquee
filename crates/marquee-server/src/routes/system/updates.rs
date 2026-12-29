//! Embedded changelog and GitHub branch update-check HTTP routes (`/system/{changelog,update-check,update-branch}`).
//!
//! Delegates changelog loading and ETag-cached branch update checks to `marquee-core::system`
//! and tracked-branch updates to `marquee-core::settings`.
//! Invariants: `/system/changelog` is self-service (`AuthUser`); update-check and update-branch require `system.settings`.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Query, State},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{IntoParams, ToSchema};

use marquee_core::{ChangelogEntry, UpdateCheckView, embedded_changelog};

use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AuthUser, RequireSystemSettings, ServerState};
use crate::proxy::RequestContext;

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
pub(super) async fn system_changelog(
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
pub(super) async fn system_update_check(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Query(query): Query<UpdateCheckQuery>,
) -> Result<Json<UpdateCheckResponse>, ApiError> {
    if query.refresh {
        state
            .check_ops_rate_limit("system.update_check_refresh", principal.user_id)
            .await?;
    }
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
pub(super) async fn save_update_branch(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Json(body): Json<UpdateBranchRequest>,
) -> Result<Json<UpdateBranchResponse>, ApiError> {
    let _reload_guard = state.general_settings_lock.lock().await;
    let branch = state
        .runtime
        .settings
        .update_update_branch(&body.branch)
        .await?;
    drop(_reload_guard);
    state
        .record_audit(
            Some(principal.user_id),
            "system.update_branch_updated",
            None,
            &ctx,
            json!({ "branch": branch }),
        )
        .await;
    Ok(Json(UpdateBranchResponse { branch }))
}
