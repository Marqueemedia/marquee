//! Version target CRUD, monitoring toggle, and bulk-edit HTTP handlers (`/targets/*`, `/episodes/monitoring`).
//!
//! Owns request validation, rate limiting, audit recording, and delegation to `marquee-core::targets`.
//! Does *not* own cross-library target moves (`targets::relocation`) or tracked file routes
//! (`targets::files`).
//! Invariants: `create_target` rejects `search_on_add && monitored` with `403` when lacking
//! `queue.manage`; typed RBAC extractors run before `Path`/`Query`/`JsonObject`.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde_json::json;

use marquee_core::jobs::target_search_dedup_key;
use marquee_core::{
    BulkUpdateTargetsInput, CreateVersionTargetInput, EnqueueJobRequest, JOB_TARGET_SEARCH,
    TargetListFilter, UpdateVersionTargetInput,
};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::{
    LibraryId, MediaItemId, QualityProfileId, QueueClass, RoutingMode, TagId, VersionTargetId,
};

use super::super::{MAX_EPISODE_IDS, MAX_TAG_IDS, MAX_TARGET_IDS, validate_vec_bound};
use super::dto::{
    ApplyMonitorPresetBody, BulkEditTargetsBody, CreateTargetBody, DeleteTargetQuery,
    ListTargetsQuery, SetEpisodesMonitoringBody, SetSeasonMonitoringBody, UpdateTargetBody,
    VersionTargetDetailResponse, VersionTargetSummaryResponse,
};
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{
    RequireLibraryDelete, RequireLibraryManage, RequireLibraryView, ServerState,
};
use crate::proxy::RequestContext;

#[utoipa::path(
    post,
    path = "/media/{id}/targets",
    tag = "Targets",
    params(("id" = MediaItemId, Path, description = "Media item ID")),
    request_body = CreateTargetBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Version target created", body = VersionTargetDetailResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn create_target(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<CreateTargetBody>,
) -> Result<(StatusCode, Json<VersionTargetDetailResponse>), ApiError> {
    if body.search_on_add && body.monitored {
        principal.require_permission("queue.manage")?;
    }
    state
        .check_interactive_rate_limit("media.target_create", principal.user_id)
        .await?;
    validate_vec_bound("tag_ids", body.tag_ids.len(), MAX_TAG_IDS)?;
    let library_id = body.library_id;
    let root_folder_id = body.root_folder_id;
    let explicit_label = body
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let label = if let Some(lbl) = explicit_label {
        lbl
    } else {
        state
            .runtime
            .targets
            .resolve_default_label_for_new_target(
                MediaItemId::new(id),
                library_id,
                body.quality_profile_id,
                body.inherit_library_defaults,
                body.source_kind,
            )
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| "Default".to_string())
    };
    let target = state
        .runtime
        .targets
        .create_target_with_routing(
            CreateVersionTargetInput {
                media_item_id: MediaItemId::new(id),
                library_id,
                root_folder_id,
                label,
                folder_path: body.folder_path,
                quality_profile_id: body.quality_profile_id,
                monitored: body.monitored,
                monitor_preset: body.monitor_preset,
                monitor_new_items: body.monitor_new_items,
                edition: body.edition,
                preferred_language: body.preferred_language,
                minimum_availability: body.minimum_availability,
                use_season_folders: body.use_season_folders,
                source_kind: body.source_kind,
                tag_ids: body.tag_ids,
                inherit_library_defaults: body.inherit_library_defaults,
                inherit_library_default_tags: body.inherit_library_default_tags,
            },
            body.routing_mode.unwrap_or(RoutingMode::Auto),
            body.routed_by_rule_id,
        )
        .await?;

    state
        .record_audit(
            Some(principal.user_id),
            "media.target_created",
            None,
            &ctx,
            json!({
                "media_item_id": id,
                "target_id": target.summary.id.as_i64(),
                "library_id": library_id.as_i64(),
                "root_folder_id": root_folder_id.as_i64(),
                "search_on_add": body.search_on_add,
            }),
        )
        .await;

    if body.search_on_add && target.summary.monitored {
        let target_id = target.summary.id;
        if let Err(err) = state
            .runtime
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: JOB_TARGET_SEARCH.to_string(),
                queue_class: QueueClass::ExternalApi,
                dedup_key: Some(target_search_dedup_key(target_id.as_i64())),
                priority: 10,
                payload: json!({ "version_target_id": target_id.as_i64() }),
                max_attempts: 1,
                created_by_user_id: Some(principal.user_id),
            })
            .await
        {
            tracing::warn!(
                version_target_id = %target_id,
                error = %err,
                "failed enqueuing search_on_add target_search job"
            );
        }
    }

    Ok((StatusCode::CREATED, Json(target.into())))
}

#[utoipa::path(
    get,
    path = "/targets",
    tag = "Targets",
    params(ListTargetsQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated version targets", body = Paginated<VersionTargetSummaryResponse>),
        (status = 400, description = "Invalid query", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn list_targets(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(_principal): RequireLibraryView,
    Query(q): Query<ListTargetsQuery>,
) -> Result<Json<Paginated<VersionTargetSummaryResponse>>, ApiError> {
    let page = PageRequest {
        page: q.page,
        page_size: q.page_size,
    };
    let res = state
        .runtime
        .targets
        .list_targets(
            TargetListFilter {
                library_id: q.library_id.map(LibraryId::new),
                media_item_id: q.media_item_id.map(MediaItemId::new),
                monitored: q.monitored,
                wanted_missing: q.wanted_missing,
                wanted_cutoff: q.wanted_cutoff,
                tag_id: q.tag_id.map(TagId::new),
                quality_profile_id: q.quality_profile_id.map(QualityProfileId::new),
            },
            page,
        )
        .await?;
    Ok(Json(Paginated {
        items: res.items.into_iter().map(Into::into).collect(),
        page: res.page,
        page_size: res.page_size,
        total: res.total,
        has_more: res.has_more,
        next_cursor: res.next_cursor,
    }))
}

#[utoipa::path(
    get,
    path = "/targets/{id}",
    tag = "Targets",
    params(("id" = VersionTargetId, Path, description = "Version target ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Version target detail", body = VersionTargetDetailResponse),
        (status = 400, description = "Invalid ID", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_target(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(_principal): RequireLibraryView,
    Path(id): Path<i64>,
) -> Result<Json<VersionTargetDetailResponse>, ApiError> {
    let target = state
        .runtime
        .targets
        .get_target(VersionTargetId::new(id))
        .await?;
    Ok(Json(target.into()))
}

#[utoipa::path(
    patch,
    path = "/targets/{id}",
    tag = "Targets",
    params(("id" = VersionTargetId, Path, description = "Version target ID")),
    request_body = UpdateTargetBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Version target updated", body = VersionTargetDetailResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn update_target(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<UpdateTargetBody>,
) -> Result<Json<VersionTargetDetailResponse>, ApiError> {
    state
        .check_interactive_rate_limit("media.target_update", principal.user_id)
        .await?;
    if let Some(ref tags) = body.tag_ids {
        validate_vec_bound("tag_ids", tags.len(), MAX_TAG_IDS)?;
    }
    let updated = state
        .runtime
        .targets
        .update_target(
            VersionTargetId::new(id),
            UpdateVersionTargetInput {
                label: body.label,
                folder_path: body.folder_path,
                root_folder_id: body.root_folder_id,
                quality_profile_id: body.quality_profile_id,
                monitored: body.monitored,
                monitor_preset: body.monitor_preset,
                monitor_new_items: body.monitor_new_items,
                edition: body.edition,
                preferred_language: body.preferred_language,
                minimum_availability: body.minimum_availability,
                use_season_folders: body.use_season_folders,
                tag_ids: body.tag_ids,
                routing_mode: body.routing_mode,
                routed_by_rule_id: body.routed_by_rule_id,
                suppress_auto_move: false,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media.target_updated",
            None,
            &ctx,
            json!({
                "target_id": id,
                "library_id": updated.summary.library_id.as_i64(),
                "monitored": updated.summary.monitored,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/targets/{id}",
    tag = "Targets",
    params(
        ("id" = VersionTargetId, Path, description = "Version target ID"),
        DeleteTargetQuery
    ),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Version target deleted"),
        (status = 400, description = "Invalid ID or query", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn delete_target(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryDelete(principal): RequireLibraryDelete,
    Path(id): Path<i64>,
    Query(q): Query<DeleteTargetQuery>,
) -> Result<StatusCode, ApiError> {
    state
        .check_interactive_rate_limit("media.target_delete", principal.user_id)
        .await?;
    state
        .runtime
        .targets
        .delete_target(
            VersionTargetId::new(id),
            q.delete_files,
            q.add_import_exclusion,
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media.target_deleted",
            None,
            &ctx,
            json!({
                "target_id": id,
                "delete_files": q.delete_files,
                "add_import_exclusion": q.add_import_exclusion,
            }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    patch,
    path = "/targets/{id}/monitoring",
    tag = "Targets",
    params(("id" = VersionTargetId, Path, description = "Version target ID")),
    request_body = ApplyMonitorPresetBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Monitor preset applied", body = VersionTargetDetailResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn apply_target_monitor_preset(
    State(state): State<Arc<ServerState>>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<ApplyMonitorPresetBody>,
) -> Result<Json<VersionTargetDetailResponse>, ApiError> {
    state
        .check_interactive_rate_limit("media.target_monitoring", principal.user_id)
        .await?;
    let updated = state
        .runtime
        .targets
        .apply_monitor_preset(VersionTargetId::new(id), body.preset)
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    patch,
    path = "/targets/{id}/seasons/{season_number}/monitoring",
    tag = "Targets",
    params(
        ("id" = VersionTargetId, Path, description = "Version target ID"),
        ("season_number" = i32, Path, description = "Season number")
    ),
    request_body = SetSeasonMonitoringBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Season episodes monitoring updated", body = VersionTargetDetailResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn set_season_monitoring(
    State(state): State<Arc<ServerState>>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path((id, season_number)): Path<(i64, i32)>,
    JsonObject(body): JsonObject<SetSeasonMonitoringBody>,
) -> Result<Json<VersionTargetDetailResponse>, ApiError> {
    state
        .check_interactive_rate_limit("media.target_monitoring", principal.user_id)
        .await?;
    let updated = state
        .runtime
        .targets
        .set_season_monitoring(VersionTargetId::new(id), season_number, body.monitored)
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    patch,
    path = "/episodes/monitoring",
    tag = "Targets",
    request_body = SetEpisodesMonitoringBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Episode monitoring updated", body = VersionTargetDetailResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn set_episodes_monitoring(
    State(state): State<Arc<ServerState>>,
    RequireLibraryManage(principal): RequireLibraryManage,
    JsonObject(body): JsonObject<SetEpisodesMonitoringBody>,
) -> Result<Json<VersionTargetDetailResponse>, ApiError> {
    state
        .check_interactive_rate_limit("media.target_monitoring", principal.user_id)
        .await?;
    validate_vec_bound("episode_ids", body.episode_ids.len(), MAX_EPISODE_IDS)?;
    let updated = state
        .runtime
        .targets
        .set_episode_monitoring(body.version_target_id, &body.episode_ids, body.monitored)
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    post,
    path = "/targets/bulk-edit",
    tag = "Targets",
    request_body = BulkEditTargetsBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Targets updated in bulk", body = [VersionTargetSummaryResponse]),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn bulk_edit_targets(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    JsonObject(body): JsonObject<BulkEditTargetsBody>,
) -> Result<Json<Vec<VersionTargetSummaryResponse>>, ApiError> {
    state
        .check_interactive_rate_limit("media.targets_bulk_edit", principal.user_id)
        .await?;
    validate_vec_bound("target_ids", body.target_ids.len(), MAX_TARGET_IDS)?;
    validate_vec_bound("add_tag_ids", body.add_tag_ids.len(), MAX_TAG_IDS)?;
    validate_vec_bound("remove_tag_ids", body.remove_tag_ids.len(), MAX_TAG_IDS)?;
    let requested_count = body.target_ids.len();
    let updated = state
        .runtime
        .targets
        .bulk_update_targets(BulkUpdateTargetsInput {
            target_ids: body.target_ids,
            label: body.label,
            monitored: body.monitored,
            monitor_preset: body.monitor_preset,
            monitor_new_items: body.monitor_new_items,
            use_season_folders: body.use_season_folders,
            quality_profile_id: body.quality_profile_id,
            root_folder_id: body.root_folder_id,
            minimum_availability: body.minimum_availability,
            add_tag_ids: body.add_tag_ids,
            remove_tag_ids: body.remove_tag_ids,
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media.targets_bulk_edited",
            None,
            &ctx,
            json!({
                "requested_count": requested_count,
                "updated_count": updated.len(),
            }),
        )
        .await;
    Ok(Json(updated.into_iter().map(Into::into).collect()))
}
