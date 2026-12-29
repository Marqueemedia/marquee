//! Library, root folder, and scan trigger HTTP routes (`/libraries/*`).
//!
//! Delegates library/root-folder CRUD and asynchronous library scan enqueuing to
//! `marquee-core::libraries` and `marquee-core::jobs`.
//! Invariants: reads require `library.view`; creating with `root_folders` or adding a root folder
//! requires `library.manage` + `system.settings`; updates/scans require `library.manage`; deletes
//! require `library.delete` (`DELETE /libraries/root-folders/{id}` stays `library.delete` on v1).

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::jobs::{
    DEDUP_ANIME_MAPPING_SYNC, DEDUP_LIBRARY_SCAN_ALL, library_scan_dedup_key,
};
use marquee_core::{
    CreateLibraryInput, EnqueueJobRequest, JOB_ANIME_MAPPING_SYNC, JOB_LIBRARY_SCAN,
    JOB_LIBRARY_SCAN_ALL, LibraryTagRef, LibraryView, RootFolderView, UpdateLibraryInput,
};
use marquee_domain::{
    LibraryId, MediaType, MinimumAvailability, MonitorPreset, QualityProfileId, QueueClass,
    RootFolderId, ScanLabelMode, ScanProfileMode, TagId,
};

use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{
    RequireLibraryDelete, RequireLibraryManage, RequireLibraryManageAndSystemSettings,
    RequireLibraryView, ServerState,
};
use crate::proxy::RequestContext;
use crate::routes::jobs::AsyncJobAcceptedResponse;

#[derive(Debug, Serialize, ToSchema)]
pub struct LibraryTagResponse {
    pub id: TagId,
    pub name: String,
}

impl From<LibraryTagRef> for LibraryTagResponse {
    fn from(t: LibraryTagRef) -> Self {
        Self {
            id: t.id,
            name: t.name,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RootFolderResponse {
    pub id: RootFolderId,
    pub library_id: LibraryId,
    pub path: String,
    pub is_default: bool,
    pub created_at: DateTime<Utc>,
}

impl From<RootFolderView> for RootFolderResponse {
    fn from(r: RootFolderView) -> Self {
        Self {
            id: r.id,
            library_id: r.library_id,
            path: r.path,
            is_default: r.is_default,
            created_at: r.created_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct LibraryResponse {
    pub id: LibraryId,
    pub name: String,
    pub media_type: MediaType,
    pub default_quality_profile_id: Option<QualityProfileId>,
    pub default_daily_quality_profile_id: Option<QualityProfileId>,
    pub scan_quality_profile_mode: ScanProfileMode,
    pub scan_quality_profile_id: Option<QualityProfileId>,
    pub scan_label_mode: ScanLabelMode,
    pub scan_custom_label: Option<String>,
    pub default_monitor_preset: MonitorPreset,
    pub default_minimum_availability: MinimumAvailability,
    pub default_use_season_folders: bool,
    pub monitor_on_scan: bool,
    pub enabled: bool,
    pub is_default: bool,
    pub root_folders: Vec<RootFolderResponse>,
    pub default_tags: Vec<LibraryTagResponse>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<LibraryView> for LibraryResponse {
    fn from(v: LibraryView) -> Self {
        Self {
            id: v.id,
            name: v.name,
            media_type: v.media_type,
            default_quality_profile_id: v.default_quality_profile_id,
            default_daily_quality_profile_id: v.default_daily_quality_profile_id,
            scan_quality_profile_mode: v.scan_quality_profile_mode,
            scan_quality_profile_id: v.scan_quality_profile_id,
            scan_label_mode: v.scan_label_mode,
            scan_custom_label: v.scan_custom_label,
            default_monitor_preset: v.default_monitor_preset,
            default_minimum_availability: v.default_minimum_availability,
            default_use_season_folders: v.default_use_season_folders,
            monitor_on_scan: v.monitor_on_scan,
            enabled: v.enabled,
            is_default: v.is_default,
            root_folders: v.root_folders.into_iter().map(Into::into).collect(),
            default_tags: v.default_tags.into_iter().map(Into::into).collect(),
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

fn default_true() -> bool {
    true
}

const MAX_ROOT_FOLDERS: usize = 64;
const MAX_DEFAULT_TAG_IDS: usize = 100;

fn deserialize_double_option<'de, T, D>(de: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(de).map(Some)
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateLibraryBody {
    pub name: String,
    pub media_type: MediaType,
    pub default_quality_profile_id: Option<QualityProfileId>,
    pub default_daily_quality_profile_id: Option<QualityProfileId>,
    pub scan_quality_profile_mode: Option<ScanProfileMode>,
    pub scan_quality_profile_id: Option<QualityProfileId>,
    pub scan_label_mode: Option<ScanLabelMode>,
    pub scan_custom_label: Option<String>,
    pub default_monitor_preset: Option<MonitorPreset>,
    pub default_minimum_availability: Option<MinimumAvailability>,
    #[serde(default = "default_true")]
    pub default_use_season_folders: bool,
    #[serde(default)]
    pub monitor_on_scan: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub root_folders: Vec<String>,
    #[serde(default)]
    pub default_tag_ids: Vec<TagId>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateLibraryBody {
    pub name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<QualityProfileId>)]
    pub default_quality_profile_id: Option<Option<QualityProfileId>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<QualityProfileId>)]
    pub default_daily_quality_profile_id: Option<Option<QualityProfileId>>,
    pub scan_quality_profile_mode: Option<ScanProfileMode>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<QualityProfileId>)]
    pub scan_quality_profile_id: Option<Option<QualityProfileId>>,
    pub scan_label_mode: Option<ScanLabelMode>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub scan_custom_label: Option<Option<String>>,
    pub default_monitor_preset: Option<MonitorPreset>,
    pub default_minimum_availability: Option<MinimumAvailability>,
    pub default_use_season_folders: Option<bool>,
    pub monitor_on_scan: Option<bool>,
    pub enabled: Option<bool>,
    pub is_default: Option<bool>,
    pub default_tag_ids: Option<Vec<TagId>>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AddRootFolderBody {
    pub path: String,
    #[serde(default)]
    pub is_default: bool,
}

#[utoipa::path(
    get,
    path = "/libraries",
    tag = "Libraries",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "List libraries", body = [LibraryResponse]),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn list_libraries(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(_principal): RequireLibraryView,
) -> Result<Json<Vec<LibraryResponse>>, ApiError> {
    let libs = state.runtime.libraries.list().await?;
    Ok(Json(libs.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/libraries",
    tag = "Libraries",
    request_body = CreateLibraryBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Library created", body = LibraryResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn create_library(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    JsonObject(body): JsonObject<CreateLibraryBody>,
) -> Result<(StatusCode, Json<LibraryResponse>), ApiError> {
    state
        .check_interactive_rate_limit("libraries.create", principal.user_id)
        .await?;
    if !body.root_folders.is_empty() {
        principal.require_permission("system.settings")?;
    }
    if body.root_folders.len() > MAX_ROOT_FOLDERS {
        return Err(ApiError::BadRequest(format!(
            "Cannot specify more than {MAX_ROOT_FOLDERS} root folders"
        )));
    }
    if body.default_tag_ids.len() > MAX_DEFAULT_TAG_IDS {
        return Err(ApiError::BadRequest(format!(
            "Cannot attach more than {MAX_DEFAULT_TAG_IDS} default tags"
        )));
    }
    let created = state
        .runtime
        .libraries
        .create(CreateLibraryInput {
            name: body.name,
            media_type: body.media_type,
            default_quality_profile_id: body.default_quality_profile_id,
            default_daily_quality_profile_id: body.default_daily_quality_profile_id,
            scan_quality_profile_mode: body
                .scan_quality_profile_mode
                .unwrap_or(ScanProfileMode::None),
            scan_quality_profile_id: body.scan_quality_profile_id,
            scan_label_mode: body.scan_label_mode.unwrap_or_default(),
            scan_custom_label: body.scan_custom_label,
            default_monitor_preset: body.default_monitor_preset.unwrap_or(MonitorPreset::All),
            default_minimum_availability: body
                .default_minimum_availability
                .unwrap_or(MinimumAvailability::Released),
            default_use_season_folders: body.default_use_season_folders,
            monitor_on_scan: body.monitor_on_scan,
            enabled: body.enabled,
            is_default: body.is_default,
            root_folders: body.root_folders,
            default_tag_ids: body.default_tag_ids,
        })
        .await?;
    let mut anime_mapping_sync_job_id: Option<i64> = None;
    if created.media_type == MediaType::Anime
        && principal.has_permission("system.settings")
        && let Ok(meta) = state.runtime.settings.get_metadata().await
        && meta.settings.anime_mapping_sync_enabled
        && let Ok(enqueued) = state
            .runtime
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: JOB_ANIME_MAPPING_SYNC.to_string(),
                queue_class: QueueClass::ExternalApi,
                dedup_key: Some(DEDUP_ANIME_MAPPING_SYNC.to_string()),
                priority: 0,
                payload: json!({ "trigger": "anime_library_created" }),
                max_attempts: 1,
                created_by_user_id: Some(principal.user_id),
            })
            .await
    {
        anime_mapping_sync_job_id = Some(enqueued.job_id.as_i64());
    }
    let mut audit_details = json!({
        "library_id": created.id.as_i64(),
        "name": created.name,
        "media_type": created.media_type,
    });
    if let Some(job_id) = anime_mapping_sync_job_id
        && let Some(obj) = audit_details.as_object_mut()
    {
        obj.insert("anime_mapping_sync_job_id".to_string(), json!(job_id));
    }
    state
        .record_audit(
            Some(principal.user_id),
            "library.created",
            None,
            &ctx,
            audit_details,
        )
        .await;
    Ok((StatusCode::CREATED, Json(created.into())))
}

#[utoipa::path(
    get,
    path = "/libraries/{id}",
    tag = "Libraries",
    params(("id" = LibraryId, Path, description = "Library ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Library details", body = LibraryResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn get_library(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(_principal): RequireLibraryView,
    Path(id): Path<i64>,
) -> Result<Json<LibraryResponse>, ApiError> {
    let lib = state.runtime.libraries.get(LibraryId::new(id)).await?;
    Ok(Json(lib.into()))
}

#[utoipa::path(
    patch,
    path = "/libraries/{id}",
    tag = "Libraries",
    params(("id" = LibraryId, Path, description = "Library ID")),
    request_body = UpdateLibraryBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Library updated", body = LibraryResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn update_library(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<UpdateLibraryBody>,
) -> Result<Json<LibraryResponse>, ApiError> {
    state
        .check_interactive_rate_limit("libraries.update", principal.user_id)
        .await?;
    if body
        .default_tag_ids
        .as_ref()
        .is_some_and(|tags| tags.len() > MAX_DEFAULT_TAG_IDS)
    {
        return Err(ApiError::BadRequest(format!(
            "Cannot attach more than {MAX_DEFAULT_TAG_IDS} default tags"
        )));
    }
    let updated = state
        .runtime
        .libraries
        .update(
            LibraryId::new(id),
            UpdateLibraryInput {
                name: body.name,
                default_quality_profile_id: body.default_quality_profile_id,
                default_daily_quality_profile_id: body.default_daily_quality_profile_id,
                scan_quality_profile_mode: body.scan_quality_profile_mode,
                scan_quality_profile_id: body.scan_quality_profile_id,
                scan_label_mode: body.scan_label_mode,
                scan_custom_label: body.scan_custom_label,
                default_monitor_preset: body.default_monitor_preset,
                default_minimum_availability: body.default_minimum_availability,
                default_use_season_folders: body.default_use_season_folders,
                monitor_on_scan: body.monitor_on_scan,
                enabled: body.enabled,
                is_default: body.is_default,
                default_tag_ids: body.default_tag_ids,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "library.updated",
            None,
            &ctx,
            json!({
                "library_id": updated.id.as_i64(),
                "name": updated.name,
                "enabled": updated.enabled,
                "is_default": updated.is_default,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/libraries/{id}",
    tag = "Libraries",
    params(("id" = LibraryId, Path, description = "Library ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Library deleted"),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Active download or move in progress", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn delete_library(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryDelete(principal): RequireLibraryDelete,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state
        .check_interactive_rate_limit("libraries.delete", principal.user_id)
        .await?;
    state.runtime.libraries.delete(LibraryId::new(id)).await?;
    state
        .record_audit(
            Some(principal.user_id),
            "library.deleted",
            None,
            &ctx,
            json!({ "library_id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/libraries/{id}/root-folders",
    tag = "Libraries",
    params(("id" = LibraryId, Path, description = "Library ID")),
    request_body = AddRootFolderBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Root folder added", body = RootFolderResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Library not found", body = ErrorEnvelope),
        (status = 409, description = "Duplicate path", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn add_root_folder(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManageAndSystemSettings(principal): RequireLibraryManageAndSystemSettings,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<AddRootFolderBody>,
) -> Result<(StatusCode, Json<RootFolderResponse>), ApiError> {
    state
        .check_ops_rate_limit("libraries.add_root_folder", principal.user_id)
        .await?;
    let rf = state
        .runtime
        .libraries
        .add_root_folder(LibraryId::new(id), &body.path, body.is_default)
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "library.root_folder_added",
            None,
            &ctx,
            json!({
                "library_id": id,
                "root_folder_id": rf.id.as_i64(),
                "path": rf.path,
            }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(rf.into())))
}

#[utoipa::path(
    delete,
    path = "/libraries/root-folders/{id}",
    tag = "Libraries",
    params(("id" = RootFolderId, Path, description = "Root folder ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Root folder deleted"),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Root folder still referenced", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn delete_root_folder(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryDelete(principal): RequireLibraryDelete,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state
        .check_interactive_rate_limit("libraries.delete_root_folder", principal.user_id)
        .await?;
    state
        .runtime
        .libraries
        .delete_root_folder(RootFolderId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "library.root_folder_deleted",
            None,
            &ctx,
            json!({ "root_folder_id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/libraries/{id}/scan",
    tag = "Libraries",
    params(("id" = LibraryId, Path, description = "Library ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 202, description = "Library scan job queued", body = AsyncJobAcceptedResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Library not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn scan_library(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    state
        .check_ops_rate_limit("libraries.scan", principal.user_id)
        .await?;
    let lib_id = LibraryId::new(id);
    let _ = state.runtime.libraries.get(lib_id).await?;
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_LIBRARY_SCAN.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some(library_scan_dedup_key(id)),
            priority: 5,
            payload: json!({ "library_id": lib_id }),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "library.scan_queued",
            None,
            &ctx,
            json!({ "library_id": id, "job_id": enqueued.job_id.as_i64() }),
        )
        .await;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

#[utoipa::path(
    post,
    path = "/libraries/scan-all",
    tag = "Libraries",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 202, description = "All-libraries scan job queued", body = AsyncJobAcceptedResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn scan_all_libraries(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    state
        .check_ops_rate_limit("libraries.scan_all", principal.user_id)
        .await?;
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_LIBRARY_SCAN_ALL.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some(DEDUP_LIBRARY_SCAN_ALL.to_string()),
            priority: 5,
            payload: json!({}),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "library.scan_queued",
            None,
            &ctx,
            json!({ "scope": "all", "job_id": enqueued.job_id.as_i64() }),
        )
        .await;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_libraries, create_library))
        .routes(routes!(scan_all_libraries))
        .routes(routes!(get_library, update_library, delete_library))
        .routes(routes!(add_root_folder))
        .routes(routes!(delete_root_folder))
        .routes(routes!(scan_library))
}
