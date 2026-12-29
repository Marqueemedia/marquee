//! Global external import list HTTP routes (`/import-lists/*`).
//!
//! Owns global import list CRUD, provider connectivity testing, manual/bulk sync triggers, and
//! multi-user sharing banner/policy endpoints while delegating persistence and sync orchestration
//! to `marquee-core::import_lists`. DTOs live in `import_lists::dto`; OAuth and browse picker
//! endpoints live in `import_lists::oauth`.
//! Invariants: all endpoints require `system.settings`; multi-user sharing mutations require an
//! interactive `SessionSystemSettings`; CRUD and sharing updates record audit events.

mod dto;
mod oauth;

pub use dto::*;

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use secrecy::ExposeSecret;
use serde_json::json;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::jobs::{DEDUP_IMPORT_LIST_SYNC_ALL, import_list_sync_dedup_key};
use marquee_core::{
    CreateImportListInput, EnqueueJobRequest, JOB_IMPORT_LIST_SYNC, JOB_IMPORT_LIST_SYNC_ALL,
    UpdateImportListInput,
};
use marquee_domain::{ImportListId, QueueClass};

use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{RequireSystemSettings, ServerState, SessionSystemSettings};
use crate::proxy::RequestContext;
use crate::routes::jobs::AsyncJobAcceptedResponse;

#[utoipa::path(
    get,
    path = "/import-lists",
    tag = "Import Lists",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Configured import lists", body = [ImportListResponse]),
        (status = 403, description = "Requires system.settings permission", body = ErrorEnvelope)
    )
)]
async fn list_import_lists(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(_principal): RequireSystemSettings,
) -> Result<Json<Vec<ImportListResponse>>, ApiError> {
    let items = state.runtime.import_lists.list().await?;
    Ok(Json(items.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/import-lists",
    tag = "Import Lists",
    request_body = CreateImportListBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Import list created", body = ImportListResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn create_import_list(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<CreateImportListBody>,
) -> Result<(StatusCode, Json<ImportListResponse>), ApiError> {
    state
        .check_interactive_rate_limit("import_list.create", principal.user_id)
        .await?;
    let created = state
        .runtime
        .import_lists
        .create_for_actor(
            CreateImportListInput {
                name: body.name,
                provider: body.provider,
                enabled: body.enabled,
                action: body.action,
                media_filter: body.media_filter,
                config: body.config,
                secret_override: body.secret_override,
                trakt_oauth_grant_id: body.trakt_oauth_grant_id,
                oauth_grant_id: body.oauth_grant_id,
                show_on_discover: body.show_on_discover,
                discover_sort_order: body.discover_sort_order,
                shared_with_users: body.shared_with_users,
                sync_level: body.sync_level,
                target_library_id: body.target_library_id,
                quality_profile_id: body.quality_profile_id,
                root_folder_id: body.root_folder_id,
                monitored: body.monitored,
                search_on_add: body.search_on_add,
                min_rating: body.min_rating,
                min_year: body.min_year,
                max_items_per_sync: body.max_items_per_sync,
                sync_interval_minutes: body.sync_interval_minutes,
                request_user_id: body.request_user_id,
                tag_ids: body.tag_ids,
            },
            Some(&principal),
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "import_list.created",
            Some("import_list"),
            &ctx,
            json!({
                "import_list_id": created.id.as_i64(),
                "name": created.name,
                "provider": created.provider.as_str(),
            }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(created.into())))
}

#[utoipa::path(
    get,
    path = "/import-lists/{id}",
    tag = "Import Lists",
    params(("id" = ImportListId, Path, description = "Import list ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Import list details", body = ImportListResponse),
        (status = 403, description = "Requires system.settings permission", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn get_import_list(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(_principal): RequireSystemSettings,
    Path(id): Path<ImportListId>,
) -> Result<Json<ImportListResponse>, ApiError> {
    let item = state.runtime.import_lists.get(id).await?;
    Ok(Json(item.into()))
}

#[utoipa::path(
    put,
    path = "/import-lists/{id}",
    tag = "Import Lists",
    params(("id" = ImportListId, Path, description = "Import list ID")),
    request_body = UpdateImportListBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Import list updated", body = ImportListResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn update_import_list(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<ImportListId>,
    JsonObject(body): JsonObject<UpdateImportListBody>,
) -> Result<Json<ImportListResponse>, ApiError> {
    state
        .check_interactive_rate_limit("import_list.update", principal.user_id)
        .await?;
    let updated = state
        .runtime
        .import_lists
        .update_for_actor(
            id,
            UpdateImportListInput {
                name: body.name,
                enabled: body.enabled,
                action: body.action,
                media_filter: body.media_filter,
                config: body.config,
                secret_override: body.secret_override,
                clear_secret: body.clear_secret,
                trakt_oauth_grant_id: body.trakt_oauth_grant_id,
                oauth_grant_id: body.oauth_grant_id,
                show_on_discover: body.show_on_discover,
                discover_sort_order: body.discover_sort_order,
                shared_with_users: body.shared_with_users,
                sync_level: body.sync_level,
                target_library_id: body.target_library_id,
                quality_profile_id: body.quality_profile_id,
                root_folder_id: body.root_folder_id,
                monitored: body.monitored,
                search_on_add: body.search_on_add,
                min_rating: body.min_rating,
                min_year: body.min_year,
                max_items_per_sync: body.max_items_per_sync,
                sync_interval_minutes: body.sync_interval_minutes,
                request_user_id: body.request_user_id,
                tag_ids: body.tag_ids,
            },
            Some(&principal),
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "import_list.updated",
            Some("import_list"),
            &ctx,
            json!({
                "import_list_id": id.as_i64(),
                "name": updated.name,
                "action": updated.action.as_str(),
                "shared_with_users": updated.shared_with_users,
                "request_user_id": updated.request_user_id.map(|u| u.to_string()),
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/import-lists/{id}",
    tag = "Import Lists",
    params(("id" = ImportListId, Path, description = "Import list ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Import list deleted"),
        (status = 403, description = "Requires system.settings permission", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn delete_import_list(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<ImportListId>,
) -> Result<StatusCode, ApiError> {
    state
        .check_interactive_rate_limit("import_list.delete", principal.user_id)
        .await?;
    state
        .runtime
        .import_lists
        .delete_for_actor(id, Some(&principal))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "import_list.deleted",
            Some("import_list"),
            &ctx,
            json!({ "import_list_id": id.as_i64() }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/import-lists/test",
    tag = "Import Lists",
    request_body = TestImportListBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Import list test succeeded", body = ImportListTestResponse),
        (status = 400, description = "Invalid configuration", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Saved list not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope),
        (status = 503, description = "Provider unreachable", body = ErrorEnvelope)
    )
)]
async fn test_import_list(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<TestImportListBody>,
) -> Result<Json<ImportListTestResponse>, ApiError> {
    state
        .check_ops_rate_limit("import_list.test", principal.user_id)
        .await?;
    let override_key = body.secret_override.as_ref().map(|s| s.expose_secret());
    let grant_id = body
        .oauth_grant_id
        .as_deref()
        .or(body.trakt_oauth_grant_id.as_deref());
    let outcome = state
        .runtime
        .import_lists
        .test_list_for_actor(
            body.provider,
            &body.config,
            override_key,
            grant_id,
            body.saved_list_id,
            body.clear_secret.unwrap_or(false),
            Some(principal.user_id),
        )
        .await?;
    Ok(Json(outcome.into()))
}

#[utoipa::path(
    post,
    path = "/import-lists/{id}/sync",
    tag = "Import Lists",
    params(("id" = ImportListId, Path, description = "Import list ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 202, description = "Import list sync job queued", body = AsyncJobAcceptedResponse),
        (status = 403, description = "Requires system.settings permission", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn sync_import_list(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<ImportListId>,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    state
        .check_ops_rate_limit("import_list.sync", principal.user_id)
        .await?;
    let _ = state.runtime.import_lists.get(id).await?;
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_IMPORT_LIST_SYNC.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some(import_list_sync_dedup_key(id.as_i64())),
            priority: 5,
            payload: json!({ "import_list_id": id.as_i64() }),
            max_attempts: 2,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

#[utoipa::path(
    post,
    path = "/import-lists/sync-all",
    tag = "Import Lists",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 202, description = "Import lists sweep job queued", body = AsyncJobAcceptedResponse),
        (status = 403, description = "Requires system.settings permission", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn sync_all_import_lists(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(principal): RequireSystemSettings,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    state
        .check_ops_rate_limit("import_list.sync_all", principal.user_id)
        .await?;
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_IMPORT_LIST_SYNC_ALL.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some(DEDUP_IMPORT_LIST_SYNC_ALL.to_string()),
            priority: 5,
            payload: json!({}),
            max_attempts: 2,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

#[utoipa::path(
    get,
    path = "/import-lists/multi-user-status",
    tag = "Import Lists",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Multi-user Import List banner status", body = MultiUserImportListStatusResponse),
        (status = 403, description = "Requires system.settings permission", body = ErrorEnvelope)
    )
)]
async fn get_multi_user_status(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(_principal): RequireSystemSettings,
) -> Result<Json<MultiUserImportListStatusResponse>, ApiError> {
    let status = state.runtime.import_lists.get_multi_user_status().await?;
    Ok(Json(status.into()))
}

#[utoipa::path(
    post,
    path = "/import-lists/multi-user-sharing",
    tag = "Import Lists",
    request_body = MultiUserSharingBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Updated multi-user Import List sharing status", body = MultiUserImportListStatusResponse),
        (status = 400, description = "Invalid payload", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive session and system.settings permission", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn apply_multi_user_sharing(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionSystemSettings(principal): SessionSystemSettings,
    JsonObject(body): JsonObject<MultiUserSharingBody>,
) -> Result<Json<MultiUserImportListStatusResponse>, ApiError> {
    state
        .check_interactive_rate_limit("import_list.sharing_mode", principal.user_id)
        .await?;
    let mode_dto = body.mode;
    let status = state
        .runtime
        .import_lists
        .apply_multi_user_sharing_mode_for_actor(mode_dto.into(), Some(&principal))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "import_list.multi_user_sharing_updated",
            Some("import_list"),
            &ctx,
            json!({ "mode": mode_dto }),
        )
        .await;
    Ok(Json(status.into()))
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_import_lists, create_import_list))
        .routes(routes!(get_multi_user_status))
        .routes(routes!(apply_multi_user_sharing))
        .routes(routes!(
            get_import_list,
            update_import_list,
            delete_import_list
        ))
        .routes(routes!(test_import_list))
        .routes(routes!(sync_import_list))
        .routes(routes!(sync_all_import_lists))
        .merge(oauth::oauth_router())
}
