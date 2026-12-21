//! Multi-library routing settings, rules, evaluation, and reconciliation HTTP routes (`/routing/*`).
//!
//! Delegates version definitions, routing rule CRUD/reordering, dry-run evaluation, and reconcile
//! preview/apply jobs to `marquee-core::routing` and `marquee-core::jobs`.
//! Invariants: settings and rules require `system.settings`; evaluate/reconcile require `library.manage` (and `library.delete` for destructive reconcile actions).

use std::path::{Component, Path as FsPath};
use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{
    CreateRoutingRuleInput, EnqueueJobRequest, EvaluateRoutingInput, EvaluateRoutingOutput,
    JOB_ROUTING_RECONCILE_APPLY, MoveCollisionAction, ReconcileApplyItem, ReconcileItemPreview,
    ReconcilePreviewFilter, RoutingRuleView, RoutingSuggestion, UpdateRoutingRuleInput,
    VersionsSettings,
};
use marquee_domain::{
    CollisionAssessment, CollisionLevel, GenreId, ImportConflictPolicy, JobId, LibraryId,
    MediaItemId, MediaType, QualityProfileId, QueueClass, RootFolderId, RoutingConditions,
    RoutingEvaluationResult, RoutingMode, RoutingRuleId, RoutingStage, SiblingTargetInfo, TagId,
    VersionFolderLayout, VersionTargetId,
};

use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AuthUser, ServerState};
use crate::middleware::{RequireLibraryManage, RequireSystemSettings};
use crate::proxy::RequestContext;
use crate::routes::jobs::AsyncJobAcceptedResponse;

const MAX_ROUTING_VEC: usize = 200;
const MAX_REORDER_RULES: usize = 500;
const MAX_TAG_IDS: usize = 128;

fn validate_routing_conditions(c: &RoutingConditions) -> Result<(), ApiError> {
    for (field, len) in [
        ("conditions.tag_ids", c.tag_ids.len()),
        ("conditions.genre_ids", c.genre_ids.len()),
        ("conditions.quality_profile_ids", c.quality_profile_ids.len()),
        ("conditions.resolutions", c.resolutions.len()),
        ("conditions.hdr_formats", c.hdr_formats.len()),
        ("conditions.content_ratings", c.content_ratings.len()),
        ("conditions.original_languages", c.original_languages.len()),
    ] {
        if len > MAX_ROUTING_VEC {
            return Err(ApiError::validation(
                field,
                format!("{field} must contain at most {MAX_ROUTING_VEC} entries"),
            ));
        }
    }
    if let Some(ref rx) = c.edition_regex
        && (rx.chars().any(char::is_control) || rx.chars().count() > 256)
    {
        return Err(ApiError::validation(
            "conditions.edition_regex",
            "edition_regex must be at most 256 characters and contain no control characters",
        ));
    }
    Ok(())
}

fn deserialize_double_option<'de, T, D>(de: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(de).map(Some)
}

fn default_true() -> bool {
    true
}

fn default_conflict_policy() -> ImportConflictPolicy {
    ImportConflictPolicy::WarnKeepCurrent
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct VersionsSettingsResponse {
    pub folder_layout: VersionFolderLayout,
    pub default_label_from_library: bool,
}

impl From<VersionsSettings> for VersionsSettingsResponse {
    fn from(v: VersionsSettings) -> Self {
        Self {
            folder_layout: v.folder_layout,
            default_label_from_library: v.default_label_from_library,
        }
    }
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateVersionsSettingsBody {
    pub folder_layout: VersionFolderLayout,
    #[serde(default = "default_true")]
    pub default_label_from_library: bool,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RoutingRuleResponse {
    pub id: RoutingRuleId,
    pub name: String,
    pub priority: i32,
    pub enabled: bool,
    pub media_type: MediaType,
    pub target_library_id: LibraryId,
    pub target_library_name: String,
    pub target_root_folder_id: RootFolderId,
    pub target_root_folder_path: String,
    pub default_label: Option<String>,
    pub conditions: RoutingConditions,
    pub relocate_on_import: bool,
    pub auto_move_on_retag: bool,
    pub import_conflict_policy: ImportConflictPolicy,
    pub apply_to_unified_arr: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<RoutingRuleView> for RoutingRuleResponse {
    fn from(v: RoutingRuleView) -> Self {
        Self {
            id: v.id,
            name: v.name,
            priority: v.priority,
            enabled: v.enabled,
            media_type: v.media_type,
            target_library_id: v.target_library_id,
            target_library_name: v.target_library_name,
            target_root_folder_id: v.target_root_folder_id,
            target_root_folder_path: v.target_root_folder_path,
            default_label: v.default_label,
            conditions: v.conditions,
            relocate_on_import: v.relocate_on_import,
            auto_move_on_retag: v.auto_move_on_retag,
            import_conflict_policy: v.import_conflict_policy,
            apply_to_unified_arr: v.apply_to_unified_arr,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateRoutingRuleBody {
    pub name: String,
    pub priority: Option<i32>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub media_type: MediaType,
    pub target_library_id: LibraryId,
    pub target_root_folder_id: RootFolderId,
    pub default_label: Option<String>,
    pub conditions: RoutingConditions,
    #[serde(default)]
    pub relocate_on_import: bool,
    #[serde(default)]
    pub auto_move_on_retag: bool,
    #[serde(default = "default_conflict_policy")]
    pub import_conflict_policy: ImportConflictPolicy,
    #[serde(default)]
    pub apply_to_unified_arr: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateRoutingRuleBody {
    pub name: Option<String>,
    pub priority: Option<i32>,
    pub enabled: Option<bool>,
    pub media_type: Option<MediaType>,
    pub target_library_id: Option<LibraryId>,
    pub target_root_folder_id: Option<RootFolderId>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub default_label: Option<Option<String>>,
    pub conditions: Option<RoutingConditions>,
    pub relocate_on_import: Option<bool>,
    pub auto_move_on_retag: Option<bool>,
    pub import_conflict_policy: Option<ImportConflictPolicy>,
    pub apply_to_unified_arr: Option<bool>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ReorderRoutingRulesBody {
    pub rule_ids: Vec<RoutingRuleId>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct EvaluateRoutingBody {
    pub stage: RoutingStage,
    pub media_type: MediaType,
    pub media_item_id: Option<MediaItemId>,
    pub moving_target_id: Option<VersionTargetId>,
    #[serde(default)]
    pub tag_ids: Vec<TagId>,
    #[serde(default)]
    pub genre_ids: Vec<GenreId>,
    pub quality_profile_id: Option<QualityProfileId>,
    #[serde(default)]
    pub has_file: bool,
    pub file_resolution: Option<String>,
    pub file_hdr_format: Option<String>,
    pub content_rating: Option<String>,
    pub original_language: Option<String>,
    pub edition: Option<String>,
    pub proposed_folder_path: Option<String>,
    pub proposed_label: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct EvaluateRoutingResponse {
    pub evaluation: RoutingEvaluationResult,
    pub target_library_name: Option<String>,
    pub target_root_folder_path: Option<String>,
    pub resolved_label: Option<String>,
    pub folder_layout: VersionFolderLayout,
    pub existing_siblings: Vec<SiblingTargetInfo>,
    pub collision: Option<CollisionAssessment>,
}

impl From<EvaluateRoutingOutput> for EvaluateRoutingResponse {
    fn from(v: EvaluateRoutingOutput) -> Self {
        Self {
            evaluation: v.evaluation,
            target_library_name: v.target_library_name,
            target_root_folder_path: v.target_root_folder_path,
            resolved_label: v.resolved_label,
            folder_layout: v.folder_layout,
            existing_siblings: v.existing_siblings,
            collision: v.collision,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum MoveCollisionActionBody {
    #[default]
    Fail,
    KeepBoth,
    ReplaceExisting {
        replace_target_id: VersionTargetId,
    },
}

impl From<MoveCollisionActionBody> for MoveCollisionAction {
    fn from(v: MoveCollisionActionBody) -> Self {
        match v {
            MoveCollisionActionBody::Fail => Self::Fail,
            MoveCollisionActionBody::KeepBoth => Self::KeepBoth,
            MoveCollisionActionBody::ReplaceExisting { replace_target_id } => {
                Self::ReplaceExisting { replace_target_id }
            }
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RoutingSuggestionResponse {
    pub matched_rule_id: RoutingRuleId,
    pub matched_rule_name: String,
    pub dest_library_id: LibraryId,
    pub dest_library_name: String,
    pub dest_root_folder_id: RootFolderId,
    pub dest_root_folder_path: String,
    pub suggested_label: Option<String>,
    pub suggested_folder_path: Option<String>,
    pub collision_level: CollisionLevel,
    pub auto_move_job_id: Option<JobId>,
}

impl From<RoutingSuggestion> for RoutingSuggestionResponse {
    fn from(v: RoutingSuggestion) -> Self {
        Self {
            matched_rule_id: v.matched_rule_id,
            matched_rule_name: v.matched_rule_name,
            dest_library_id: v.dest_library_id,
            dest_library_name: v.dest_library_name,
            dest_root_folder_id: v.dest_root_folder_id,
            dest_root_folder_path: v.dest_root_folder_path,
            suggested_label: v.suggested_label,
            suggested_folder_path: v.suggested_folder_path,
            collision_level: v.collision_level,
            auto_move_job_id: v.auto_move_job_id,
        }
    }
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct ReconcilePreviewQuery {
    pub library_id: Option<LibraryId>,
    pub media_type: Option<MediaType>,
    #[serde(default)]
    pub include_pinned: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ReconcileItemPreviewResponse {
    pub version_target_id: VersionTargetId,
    pub media_item_id: MediaItemId,
    pub title: String,
    pub year: Option<i32>,
    pub media_type: MediaType,
    pub routing_mode: RoutingMode,
    pub current_library_id: LibraryId,
    pub current_library_name: String,
    pub current_root_folder_id: RootFolderId,
    pub current_root_folder_path: String,
    pub current_folder_path: String,
    pub current_label: String,
    pub matched_rule_id: RoutingRuleId,
    pub matched_rule_name: String,
    pub dest_library_id: LibraryId,
    pub dest_library_name: String,
    pub dest_root_folder_id: RootFolderId,
    pub dest_root_folder_path: String,
    pub suggested_label: Option<String>,
    pub suggested_folder_path: Option<String>,
    pub file_count: i32,
    pub total_size_bytes: i64,
    pub best_resolution: Option<String>,
    pub best_hdr: Option<String>,
    pub collision: CollisionAssessment,
    pub existing_siblings: Vec<SiblingTargetInfo>,
}

impl From<ReconcileItemPreview> for ReconcileItemPreviewResponse {
    fn from(v: ReconcileItemPreview) -> Self {
        Self {
            version_target_id: v.version_target_id,
            media_item_id: v.media_item_id,
            title: v.title,
            year: v.year,
            media_type: v.media_type,
            routing_mode: v.routing_mode,
            current_library_id: v.current_library_id,
            current_library_name: v.current_library_name,
            current_root_folder_id: v.current_root_folder_id,
            current_root_folder_path: v.current_root_folder_path,
            current_folder_path: v.current_folder_path,
            current_label: v.current_label,
            matched_rule_id: v.matched_rule_id,
            matched_rule_name: v.matched_rule_name,
            dest_library_id: v.dest_library_id,
            dest_library_name: v.dest_library_name,
            dest_root_folder_id: v.dest_root_folder_id,
            dest_root_folder_path: v.dest_root_folder_path,
            suggested_label: v.suggested_label,
            suggested_folder_path: v.suggested_folder_path,
            file_count: v.file_count,
            total_size_bytes: v.total_size_bytes,
            best_resolution: v.best_resolution,
            best_hdr: v.best_hdr,
            collision: v.collision,
            existing_siblings: v.existing_siblings,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ReconcileApplyItemBody {
    pub version_target_id: VersionTargetId,
    pub dest_library_id: LibraryId,
    pub dest_root_folder_id: RootFolderId,
    pub dest_folder_path: Option<String>,
    pub new_label: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub new_edition: Option<Option<String>>,
    pub new_tag_ids: Option<Vec<TagId>>,
    pub routed_by_rule_id: Option<RoutingRuleId>,
    #[serde(default)]
    pub collision_action: MoveCollisionActionBody,
    #[serde(default = "default_true")]
    pub move_files: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ReconcileApplyBody {
    pub items: Vec<ReconcileApplyItemBody>,
}

#[utoipa::path(
    get,
    path = "/routing/settings",
    tag = "Routing",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Versions & Multi-Library preferences", body = VersionsSettingsResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope)
    )
)]
async fn get_routing_settings(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<VersionsSettingsResponse>, ApiError> {
    if !principal.has_permission("library.manage") && !principal.has_permission("system.settings") {
        principal.require_permission("system.settings")?;
    }
    let settings = state.runtime.routing.get_settings().await?;
    Ok(Json(settings.into()))
}

#[utoipa::path(
    put,
    path = "/routing/settings",
    tag = "Routing",
    request_body = UpdateVersionsSettingsBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Updated Versions & Multi-Library preferences", body = VersionsSettingsResponse),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn update_routing_settings(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Json(body): Json<UpdateVersionsSettingsBody>,
) -> Result<Json<VersionsSettingsResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let updated = state
        .runtime
        .routing
        .update_settings(VersionsSettings {
            folder_layout: body.folder_layout,
            default_label_from_library: body.default_label_from_library,
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "routing.settings_updated",
            None,
            &ctx,
            json!({
                "folder_layout": updated.folder_layout,
                "default_label_from_library": updated.default_label_from_library,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    get,
    path = "/routing/rules",
    tag = "Routing",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Ordered list of library routing rules", body = [RoutingRuleResponse]),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope)
    )
)]
async fn list_routing_rules(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<RoutingRuleResponse>>, ApiError> {
    if !principal.has_permission("library.manage") && !principal.has_permission("system.settings") {
        principal.require_permission("system.settings")?;
    }
    let rules = state.runtime.routing.list_rules().await?;
    Ok(Json(rules.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/routing/rules",
    tag = "Routing",
    request_body = CreateRoutingRuleBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Routing rule created", body = RoutingRuleResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 409, description = "Duplicate rule name", body = ErrorEnvelope)
    )
)]
async fn create_routing_rule(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Json(body): Json<CreateRoutingRuleBody>,
) -> Result<(StatusCode, Json<RoutingRuleResponse>), ApiError> {
    principal.require_permission("system.settings")?;
    validate_routing_conditions(&body.conditions)?;
    let rule = state
        .runtime
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: body.name,
            priority: body.priority,
            enabled: body.enabled,
            media_type: body.media_type,
            target_library_id: body.target_library_id,
            target_root_folder_id: body.target_root_folder_id,
            default_label: body.default_label,
            conditions: body.conditions,
            relocate_on_import: body.relocate_on_import,
            auto_move_on_retag: body.auto_move_on_retag,
            import_conflict_policy: body.import_conflict_policy,
            apply_to_unified_arr: body.apply_to_unified_arr,
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "routing.rule_created",
            None,
            &ctx,
            json!({ "rule_id": rule.id.as_i64(), "name": rule.name }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(rule.into())))
}

#[utoipa::path(
    patch,
    path = "/routing/rules/{id}",
    tag = "Routing",
    params(("id" = RoutingRuleId, Path, description = "Routing rule ID")),
    request_body = UpdateRoutingRuleBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Routing rule updated", body = RoutingRuleResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn update_routing_rule(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
    Json(body): Json<UpdateRoutingRuleBody>,
) -> Result<Json<RoutingRuleResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    if let Some(ref cond) = body.conditions {
        validate_routing_conditions(cond)?;
    }
    let rule = state
        .runtime
        .routing
        .update_rule(
            RoutingRuleId::new(id),
            UpdateRoutingRuleInput {
                name: body.name,
                priority: body.priority,
                enabled: body.enabled,
                media_type: body.media_type,
                target_library_id: body.target_library_id,
                target_root_folder_id: body.target_root_folder_id,
                default_label: body.default_label,
                conditions: body.conditions,
                relocate_on_import: body.relocate_on_import,
                auto_move_on_retag: body.auto_move_on_retag,
                import_conflict_policy: body.import_conflict_policy,
                apply_to_unified_arr: body.apply_to_unified_arr,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "routing.rule_updated",
            None,
            &ctx,
            json!({ "rule_id": rule.id.as_i64(), "name": rule.name, "enabled": rule.enabled }),
        )
        .await;
    Ok(Json(rule.into()))
}

#[utoipa::path(
    delete,
    path = "/routing/rules/{id}",
    tag = "Routing",
    params(("id" = RoutingRuleId, Path, description = "Routing rule ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Routing rule deleted"),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn delete_routing_rule(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("system.settings")?;
    state
        .runtime
        .routing
        .delete_rule(RoutingRuleId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "routing.rule_deleted",
            None,
            &ctx,
            json!({ "rule_id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    put,
    path = "/routing/rules/reorder",
    tag = "Routing",
    request_body = ReorderRoutingRulesBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Reordered routing rules", body = [RoutingRuleResponse]),
        (status = 400, description = "Validation error", body = ErrorEnvelope)
    )
)]
async fn reorder_routing_rules(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Json(body): Json<ReorderRoutingRulesBody>,
) -> Result<Json<Vec<RoutingRuleResponse>>, ApiError> {
    principal.require_permission("system.settings")?;
    if body.rule_ids.len() > MAX_REORDER_RULES {
        return Err(ApiError::validation(
            "rule_ids",
            format!("rule_ids must contain at most {MAX_REORDER_RULES} entries"),
        ));
    }
    let count = body.rule_ids.len();
    let rules = state.runtime.routing.reorder_rules(body.rule_ids).await?;
    state
        .record_audit(
            Some(principal.user_id),
            "routing.rules_reordered",
            None,
            &ctx,
            json!({ "count": count }),
        )
        .await;
    Ok(Json(rules.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/routing/evaluate",
    tag = "Routing",
    request_body = EvaluateRoutingBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Pure routing simulation result", body = EvaluateRoutingResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope)
    )
)]
async fn evaluate_routing(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(body): Json<EvaluateRoutingBody>,
) -> Result<Json<EvaluateRoutingResponse>, ApiError> {
    if !principal.has_permission("library.manage") && !principal.has_permission("system.settings") {
        principal.require_permission("library.manage")?;
    }
    if body.tag_ids.len() > MAX_ROUTING_VEC {
        return Err(ApiError::validation(
            "tag_ids",
            format!("tag_ids must contain at most {MAX_ROUTING_VEC} entries"),
        ));
    }
    if body.genre_ids.len() > MAX_ROUTING_VEC {
        return Err(ApiError::validation(
            "genre_ids",
            format!("genre_ids must contain at most {MAX_ROUTING_VEC} entries"),
        ));
    }
    let out = state
        .runtime
        .routing
        .evaluate_for_context(EvaluateRoutingInput {
            stage: body.stage,
            media_type: body.media_type,
            media_item_id: body.media_item_id,
            moving_target_id: body.moving_target_id,
            tag_ids: body.tag_ids,
            genre_ids: body.genre_ids,
            quality_profile_id: body.quality_profile_id,
            has_file: body.has_file,
            file_resolution: body.file_resolution,
            file_hdr_format: body.file_hdr_format,
            content_rating: body.content_rating,
            original_language: body.original_language,
            edition: body.edition,
            proposed_folder_path: body.proposed_folder_path,
            proposed_label: body.proposed_label,
        })
        .await?;
    Ok(Json(out.into()))
}

#[utoipa::path(
    get,
    path = "/routing/reconcile/preview",
    tag = "Routing",
    params(ReconcilePreviewQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Dry-run diff of auto targets needing relocation", body = [ReconcileItemPreviewResponse]),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn preview_reconcile(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<ReconcilePreviewQuery>,
) -> Result<Json<Vec<ReconcileItemPreviewResponse>>, ApiError> {
    principal.require_permission("library.manage")?;
    let items = state
        .runtime
        .routing
        .preview_reconcile(ReconcilePreviewFilter {
            library_id: q.library_id,
            media_type: q.media_type,
            include_pinned: q.include_pinned,
        })
        .await?;
    Ok(Json(items.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/routing/reconcile/apply",
    tag = "Routing",
    request_body = ReconcileApplyBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 202, description = "Reconcile apply job queued", body = AsyncJobAcceptedResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn apply_reconcile(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Json(body): Json<ReconcileApplyBody>,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("library.manage")?;
    if body.items.is_empty() {
        return Err(ApiError::BadRequest(
            "items must contain at least one target to reconcile".to_string(),
        ));
    }
    if body.items.len() > 500 {
        return Err(ApiError::BadRequest(
            "items cannot exceed 500 entries".to_string(),
        ));
    }
    for item in &body.items {
        if let Some(ref tags) = item.new_tag_ids
            && tags.len() > MAX_TAG_IDS
        {
            return Err(ApiError::validation(
                "items.new_tag_ids",
                format!("new_tag_ids must contain at most {MAX_TAG_IDS} entries"),
            ));
        }
        if let Some(ref dest_path) = item.dest_folder_path
            && (dest_path.chars().any(char::is_control)
                || FsPath::new(dest_path)
                    .components()
                    .any(|c| matches!(c, Component::ParentDir)))
        {
            return Err(ApiError::validation(
                "items.dest_folder_path",
                "dest_folder_path must not contain control characters or '..' traversal segments",
            ));
        }
    }

    let requires_delete = body.items.iter().any(|item| {
        matches!(
            item.collision_action,
            MoveCollisionActionBody::ReplaceExisting { .. }
        )
    });
    if requires_delete {
        principal.require_permission("library.delete")?;
    }
    let touches_disk = requires_delete || body.items.iter().any(|item| item.move_files);
    if touches_disk {
        let mm_cfg = state
            .runtime
            .importer
            .get_media_management_config()
            .await?;
        if mm_cfg.read_only_mode {
            return Err(ApiError::Forbidden(
                "Read-Only Safe Mode is enabled; moving or replacing files on disk is blocked"
                    .to_string(),
            ));
        }
    }

    let core_items: Vec<ReconcileApplyItem> = body
        .items
        .into_iter()
        .map(|item| ReconcileApplyItem {
            version_target_id: item.version_target_id,
            dest_library_id: item.dest_library_id,
            dest_root_folder_id: item.dest_root_folder_id,
            dest_folder_path: item.dest_folder_path,
            new_label: item.new_label,
            new_edition: item.new_edition,
            new_tag_ids: item.new_tag_ids,
            routed_by_rule_id: item.routed_by_rule_id,
            collision_action: item.collision_action.into(),
            move_files: item.move_files,
        })
        .collect();

    let item_count = core_items.len();
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_ROUTING_RECONCILE_APPLY.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: None,
            priority: 10,
            payload: json!({ "items": core_items }),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;

    state
        .record_audit(
            Some(principal.user_id),
            "routing.reconcile_queued",
            None,
            &ctx,
            json!({ "item_count": item_count, "job_id": enqueued.job_id.as_i64() }),
        )
        .await;

    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(get_routing_settings, update_routing_settings))
        .routes(routes!(list_routing_rules, create_routing_rule))
        .routes(routes!(reorder_routing_rules))
        .routes(routes!(update_routing_rule, delete_routing_rule))
        .routes(routes!(evaluate_routing))
        .routes(routes!(preview_reconcile))
        .routes(routes!(apply_reconcile))
}
