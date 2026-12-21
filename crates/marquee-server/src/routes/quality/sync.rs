//! Quality sync sources, TRaSH/catalog import, bad-groups list, and sync settings HTTP routes (`/quality/sync-*`, `/quality/bad-groups*`, `/quality/catalog*`, `/quality/import`).
//!
//! Delegates upstream sync source management, catalog/raw JSON imports, and sync jobs to `marquee-core::quality`.
//! Invariants: all endpoints require `AuthUser` with `system.settings` and record audit entries on mutations.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{
    CatalogProfileEntryView, EnqueueJobRequest, ProfileSyncSourceView, SaveProfileSyncSourceInput,
};
use marquee_domain::quality::BadGroupsFeed;
use marquee_domain::{ProfileSyncSourceId, QueueClass};

use super::{MAX_SELECTED_URLS, default_true, validate_vec_bound};
use crate::error::ApiError;
use crate::extractors::JsonObject;
use crate::middleware::{AuthUser, ServerState};
use crate::middleware::{RequireSystemSettings};
use crate::proxy::RequestContext;
use crate::routes::jobs::AsyncJobAcceptedResponse;

fn default_branch() -> String {
    "master".to_string()
}

fn default_movie_mt() -> String {
    "movie".to_string()
}

fn default_any_mt() -> String {
    "any".to_string()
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
    pub github_token: Option<String>,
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

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateBadGroupsFeedBody {
    /// `"trash"` | `"dictionarry"` | `"both"` | `"custom"`
    pub source: String,
    pub custom_url: Option<String>,
    #[serde(default = "default_true")]
    pub refresh: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct DirectImportBody {
    /// `"profilarr"` or `"trash"`
    pub kind: String,
    #[serde(default = "default_any_mt")]
    pub media_type: String,
    pub payload: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CatalogQueryBody {
    /// `"profilarr"` or `"trash"`
    pub kind: String,
    pub repo_url: String,
    pub branch: String,
    pub media_type: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CatalogProfileEntryResponse {
    pub name: String,
    pub slug: String,
    pub download_url: String,
    pub kind: String,
    pub media_type: String,
    pub already_imported: bool,
}

impl From<CatalogProfileEntryView> for CatalogProfileEntryResponse {
    fn from(v: CatalogProfileEntryView) -> Self {
        Self {
            name: v.name,
            slug: v.slug,
            download_url: v.download_url,
            kind: v.kind,
            media_type: v.media_type,
            already_imported: v.already_imported,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CatalogImportBody {
    /// `"profilarr"` or `"trash"`
    pub kind: String,
    pub repo_url: String,
    pub branch: String,
    pub media_type: String,
    pub selected_urls: Vec<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CatalogImportResponse {
    pub kind: String,
    pub formats_synced: usize,
    pub profiles_synced: usize,
    pub warnings: Vec<String>,
}

#[utoipa::path(
    get,
    path = "/quality/sync-sources",
    tag = "Quality",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "List profile sync sources", body = [ProfileSyncSourceResponse]))
)]
async fn list_sync_sources(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<ProfileSyncSourceResponse>>, ApiError> {
    principal.require_permission("system.settings")?;
    let rows = state.runtime.quality.list_sync_sources().await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/quality/sync-sources",
    tag = "Quality",
    request_body = SaveProfileSyncSourceBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 201, description = "Sync source created", body = ProfileSyncSourceResponse))
)]
async fn create_sync_source(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Json(body): Json<SaveProfileSyncSourceBody>,
) -> Result<(StatusCode, Json<ProfileSyncSourceResponse>), ApiError> {
    principal.require_permission("system.settings")?;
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
    responses((status = 200, description = "Sync source updated", body = ProfileSyncSourceResponse))
)]
async fn update_sync_source(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
    Json(body): Json<SaveProfileSyncSourceBody>,
) -> Result<Json<ProfileSyncSourceResponse>, ApiError> {
    principal.require_permission("system.settings")?;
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
    responses((status = 204, description = "Sync source deleted"))
)]
async fn delete_sync_source(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("system.settings")?;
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
    responses((status = 202, description = "Profile sync job queued", body = AsyncJobAcceptedResponse))
)]
async fn run_sync_source(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("system.settings")?;
    let source_id = ProfileSyncSourceId::new(id);
    let exists = state
        .runtime
        .quality
        .list_sync_sources()
        .await?
        .iter()
        .any(|s| s.id == source_id);
    if !exists {
        return Err(ApiError::NotFound);
    }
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
    path = "/quality/bad-groups",
    tag = "Quality",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Community bad release groups feed", body = BadGroupsFeed))
)]
async fn get_bad_groups_feed(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<BadGroupsFeed>, ApiError> {
    principal.require_permission("system.settings")?;
    let feed = state.runtime.quality.get_bad_groups_feed().await?;
    Ok(Json(feed))
}

#[utoipa::path(
    put,
    path = "/quality/bad-groups",
    tag = "Quality",
    request_body = UpdateBadGroupsFeedBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Updated community bad release groups feed", body = BadGroupsFeed))
)]
async fn update_bad_groups_feed(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Json(body): Json<UpdateBadGroupsFeedBody>,
) -> Result<Json<BadGroupsFeed>, ApiError> {
    principal.require_permission("system.settings")?;
    let feed = state
        .runtime
        .quality
        .update_bad_groups_feed(&body.source, body.custom_url.as_deref(), body.refresh)
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "quality.bad_groups_updated",
            None,
            &ctx,
            json!({
                "source": feed.source,
                "custom_url": feed.custom_url,
                "refresh": body.refresh,
            }),
        )
        .await;
    Ok(Json(feed))
}

#[utoipa::path(
    post,
    path = "/quality/bad-groups/refresh",
    tag = "Quality",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Refreshed community bad release groups feed", body = BadGroupsFeed))
)]
async fn refresh_bad_groups_feed(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<BadGroupsFeed>, ApiError> {
    principal.require_permission("system.settings")?;
    let feed = state.runtime.quality.refresh_bad_groups_feed().await?;
    Ok(Json(feed))
}

#[utoipa::path(
    post,
    path = "/quality/import",
    tag = "Quality",
    request_body = DirectImportBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Direct paste import summary", body = CatalogImportResponse))
)]
async fn import_raw_payload(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Json(body): Json<DirectImportBody>,
) -> Result<Json<CatalogImportResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let summary = state
        .runtime
        .quality
        .import_raw_payload(&body.kind, &body.media_type, &body.payload)
        .await?;
    let kind = body.kind.trim().to_ascii_lowercase();
    state
        .record_audit(
            Some(principal.user_id),
            "quality.raw_payload_imported",
            None,
            &ctx,
            json!({
                "kind": kind,
                "media_type": body.media_type,
                "formats_synced": summary.custom_formats_upserted,
                "profiles_synced": summary.profiles_upserted,
            }),
        )
        .await;
    Ok(Json(CatalogImportResponse {
        kind,
        formats_synced: summary.custom_formats_upserted,
        profiles_synced: summary.profiles_upserted,
        warnings: summary.warnings,
    }))
}

#[utoipa::path(
    get,
    path = "/quality/sync-settings",
    tag = "Quality",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Quality sync settings (e.g. GitHub token configured status)", body = QualitySyncSettingsResponse))
)]
async fn get_sync_settings(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<QualitySyncSettingsResponse>, ApiError> {
    principal.require_permission("system.settings")?;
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
        (status = 400, description = "Invalid quality sync settings payload", body = crate::error::ErrorEnvelope)
    )
)]
async fn update_sync_settings(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<UpdateQualitySyncSettingsBody>,
) -> Result<Json<QualitySyncSettingsResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let configured = if body.clear_github_token {
        state.runtime.quality.set_quality_github_token(None).await?
    } else if let Some(ref token) = body.github_token {
        state
            .runtime
            .quality
            .set_quality_github_token(Some(token.as_str()))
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

#[utoipa::path(
    post,
    path = "/quality/catalog",
    tag = "Quality",
    request_body = CatalogQueryBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Available profiles from a TRaSH Guides or Profilarr repository", body = [CatalogProfileEntryResponse]),
        (status = 400, description = "Invalid catalog query parameters", body = crate::error::ErrorEnvelope)
    )
)]
async fn list_catalog(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Json(body): Json<CatalogQueryBody>,
) -> Result<Json<Vec<CatalogProfileEntryResponse>>, ApiError> {
    principal.require_permission("system.settings")?;
    let entries = state
        .runtime
        .quality
        .list_sync_catalog_profiles(&body.kind, &body.repo_url, &body.branch, &body.media_type)
        .await?;
    Ok(Json(entries.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/quality/catalog/import",
    tag = "Quality",
    request_body = CatalogImportBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Selective import summary for TRaSH Guides / Profilarr profiles", body = CatalogImportResponse),
        (status = 400, description = "Invalid catalog import request", body = crate::error::ErrorEnvelope)
    )
)]
async fn import_catalog(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Json(body): Json<CatalogImportBody>,
) -> Result<Json<CatalogImportResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    validate_vec_bound("selected_urls", body.selected_urls.len(), MAX_SELECTED_URLS)?;
    let summary = state
        .runtime
        .quality
        .import_sync_catalog_profiles(
            &body.kind,
            &body.repo_url,
            &body.branch,
            &body.media_type,
            &body.selected_urls,
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "quality.catalog_imported",
            None,
            &ctx,
            json!({
                "kind": summary.kind,
                "repo_url": body.repo_url.trim(),
                "selected_count": body.selected_urls.len(),
                "formats_synced": summary.formats_synced,
                "profiles_synced": summary.profiles_synced,
            }),
        )
        .await;
    Ok(Json(CatalogImportResponse {
        kind: summary.kind,
        formats_synced: summary.formats_synced,
        profiles_synced: summary.profiles_synced,
        warnings: summary.warnings,
    }))
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_sync_sources, create_sync_source))
        .routes(routes!(update_sync_source, delete_sync_source))
        .routes(routes!(run_sync_source))
        .routes(routes!(get_sync_settings, update_sync_settings))
        .routes(routes!(get_bad_groups_feed, update_bad_groups_feed))
        .routes(routes!(refresh_bad_groups_feed))
        .routes(routes!(list_catalog))
        .routes(routes!(import_catalog))
        .routes(routes!(import_raw_payload))
}
