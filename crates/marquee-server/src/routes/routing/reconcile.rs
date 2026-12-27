//! Routing simulation and bulk reconciliation HTTP handlers (`/routing/evaluate`, `/routing/reconcile/*`).
//!
//! Owns shared collision/suggestion DTOs (`MoveCollisionActionBody`, `RoutingSuggestionResponse`),
//! evaluation simulation, dry-run preview, and async reconcile job queueing. Does *not* own rule
//! CRUD (`routing::rules`) or file moves (`marquee-core::targets`).
//! Invariants: validates backslash `..` traversal, self-replace collisions, and safe-mode guards;
//! applies deterministic sorted target-ID dedup keys to reconcile jobs.

use std::sync::Arc;

use axum::{Extension, Json, extract::{Query, State}, http::StatusCode};
use marquee_core::{
    EnqueueJobRequest, EvaluateRoutingInput, EvaluateRoutingOutput, JOB_ROUTING_RECONCILE_APPLY,
    MoveCollisionAction, ReconcileApplyItem, ReconcileItemPreview, ReconcilePreviewFilter,
    RoutingSuggestion,
};
use marquee_domain::{
    CollisionAssessment, CollisionLevel, GenreId, JobId, LibraryId, MediaItemId, MediaType,
    QualityProfileId, QueueClass, RootFolderId, RoutingEvaluationResult, RoutingMode,
    RoutingRuleId, RoutingStage, SiblingTargetInfo, TagId, VersionFolderLayout, VersionTargetId,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{IntoParams, ToSchema};

use super::{
    MAX_DEST_FOLDER_CHARS, MAX_ELEMENT_CHARS, MAX_EVAL_FIELD_CHARS, MAX_ROUTING_VEC, MAX_TAG_IDS,
    default_true, deserialize_double_option, validate_opt_bounded_text,
};
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{
    RequireLibraryManage, RequireLibraryManageOrSystemSettings, ServerState,
};
use crate::proxy::RequestContext;
use crate::routes::jobs::AsyncJobAcceptedResponse;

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
    post,
    path = "/routing/evaluate",
    tag = "Routing",
    request_body = EvaluateRoutingBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Pure routing simulation result", body = EvaluateRoutingResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn evaluate_routing(
    State(state): State<Arc<ServerState>>,
    RequireLibraryManageOrSystemSettings(principal): RequireLibraryManageOrSystemSettings,
    JsonObject(body): JsonObject<EvaluateRoutingBody>,
) -> Result<Json<EvaluateRoutingResponse>, ApiError> {
    state
        .check_interactive_rate_limit("routing.evaluate", principal.user_id)
        .await?;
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
    validate_opt_bounded_text("file_resolution", body.file_resolution.as_deref(), MAX_ELEMENT_CHARS)?;
    validate_opt_bounded_text("file_hdr_format", body.file_hdr_format.as_deref(), MAX_ELEMENT_CHARS)?;
    validate_opt_bounded_text("content_rating", body.content_rating.as_deref(), MAX_ELEMENT_CHARS)?;
    validate_opt_bounded_text("original_language", body.original_language.as_deref(), MAX_ELEMENT_CHARS)?;
    validate_opt_bounded_text("edition", body.edition.as_deref(), MAX_EVAL_FIELD_CHARS)?;
    validate_opt_bounded_text("proposed_label", body.proposed_label.as_deref(), MAX_ELEMENT_CHARS)?;
    validate_opt_bounded_text(
        "proposed_folder_path",
        body.proposed_folder_path.as_deref(),
        MAX_DEST_FOLDER_CHARS,
    )?;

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
        (status = 400, description = "Invalid query parameter", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn preview_reconcile(
    State(state): State<Arc<ServerState>>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Query(q): Query<ReconcilePreviewQuery>,
) -> Result<Json<Vec<ReconcileItemPreviewResponse>>, ApiError> {
    state
        .check_ops_rate_limit("routing.reconcile_preview", principal.user_id)
        .await?;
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
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn apply_reconcile(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    JsonObject(body): JsonObject<ReconcileApplyBody>,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    state
        .check_ops_rate_limit("routing.reconcile_apply", principal.user_id)
        .await?;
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
        validate_opt_bounded_text("items.new_label", item.new_label.as_deref(), MAX_ELEMENT_CHARS)?;
        if let Some(Some(ref ed)) = item.new_edition {
            validate_opt_bounded_text("items.new_edition", Some(ed.as_str()), MAX_EVAL_FIELD_CHARS)?;
        }
        if let Some(ref dest_path) = item.dest_folder_path
            && (dest_path.chars().any(char::is_control)
                || dest_path.chars().count() > MAX_DEST_FOLDER_CHARS
                || dest_path.split(['/', '\\']).any(|seg| seg == ".."))
        {
            return Err(ApiError::validation(
                "items.dest_folder_path",
                format!(
                    "dest_folder_path must be at most {MAX_DEST_FOLDER_CHARS} characters without control characters or '..' segments"
                ),
            ));
        }
        if let MoveCollisionActionBody::ReplaceExisting { replace_target_id } =
            item.collision_action
            && replace_target_id == item.version_target_id
        {
            return Err(ApiError::validation(
                "items.collision_action.replace_target_id",
                "Cannot replace a target with itself",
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
    let target_ids: Vec<VersionTargetId> = core_items.iter().map(|i| i.version_target_id).collect();
    let dedup_key = marquee_core::jobs::routing_reconcile_dedup_key(&target_ids);
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_ROUTING_RECONCILE_APPLY.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some(dedup_key),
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
