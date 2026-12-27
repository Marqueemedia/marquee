//! Cross-library version target move HTTP handler (`POST /targets/{id}/move`).
//!
//! Validates destination paths, enforces `library.delete` on `ReplaceExisting` collisions,
//! checks `read_only_mode`, enqueues `JOB_TARGET_MOVE`, and emits detailed audit entries.
//! Does *not* execute file moves inline (handled asynchronously by `marquee-core::targets`).

use std::path::{Component, Path as FsPath};
use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde_json::json;

use marquee_core::jobs::target_move_dedup_key;
use marquee_core::{EnqueueJobRequest, JOB_TARGET_MOVE, MoveTargetRequest};
use marquee_domain::{QueueClass, VersionTargetId};

use super::super::{MAX_TAG_IDS, validate_vec_bound};
use super::dto::MoveTargetBody;
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{RequireLibraryManage, ServerState};
use crate::proxy::RequestContext;
use crate::routes::jobs::AsyncJobAcceptedResponse;
use crate::routes::routing::MoveCollisionActionBody;

#[utoipa::path(
    post,
    path = "/targets/{id}/move",
    tag = "Targets",
    params(("id" = VersionTargetId, Path, description = "Version target ID")),
    request_body = MoveTargetBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 202, description = "Target move job queued", body = AsyncJobAcceptedResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn move_target(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<MoveTargetBody>,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    state
        .check_ops_rate_limit("media.target_move", principal.user_id)
        .await?;
    if let Some(ref tags) = body.new_tag_ids {
        validate_vec_bound("new_tag_ids", tags.len(), MAX_TAG_IDS)?;
    }
    if let Some(ref dest_path) = body.dest_folder_path
        && (dest_path.chars().any(char::is_control)
            || dest_path.split(['/', '\\']).any(|seg| seg == "..")
            || FsPath::new(dest_path)
                .components()
                .any(|c| matches!(c, Component::ParentDir)))
    {
        return Err(ApiError::validation(
            "dest_folder_path",
            "dest_folder_path must not contain control characters or '..' traversal segments",
        ));
    }

    let target_id = VersionTargetId::new(id);
    let (collision_action_label, replace_target_id_audit) = match &body.collision_action {
        MoveCollisionActionBody::Fail => ("fail", None),
        MoveCollisionActionBody::KeepBoth => ("keep_both", None),
        MoveCollisionActionBody::ReplaceExisting { replace_target_id } => {
            principal.require_permission("library.delete")?;
            if *replace_target_id == target_id {
                return Err(ApiError::validation(
                    "collision_action",
                    "replace_target_id cannot be the same as the source target ID",
                ));
            }
            ("replace_existing", Some(replace_target_id.as_i64()))
        }
    };

    // Ensure the target exists before enqueueing background work.
    let target = state.runtime.targets.get_target(target_id).await?;

    let cfg = state
        .runtime
        .importer
        .get_media_management_config()
        .await?;
    if cfg.read_only_mode {
        if body.move_files && !target.files.is_empty() {
            return Err(marquee_core::CoreError::Forbidden(
                "Cannot move files on disk while read_only_mode is enabled".to_string(),
            )
            .into());
        }
        if let MoveCollisionActionBody::ReplaceExisting { replace_target_id } =
            &body.collision_action
        {
            let rep = state.runtime.targets.get_target(*replace_target_id).await?;
            if !rep.files.is_empty() {
                return Err(marquee_core::CoreError::Forbidden(
                    "Cannot replace existing target files while read_only_mode is enabled"
                        .to_string(),
                )
                .into());
            }
        }
    }

    let dest_library_id = body.dest_library_id;
    let dest_root_folder_id = body.dest_root_folder_id;
    let move_files = body.move_files;
    let dest_folder_path_audit = body.dest_folder_path.clone();
    let move_req = MoveTargetRequest {
        version_target_id: target_id,
        dest_library_id: body.dest_library_id,
        dest_root_folder_id: body.dest_root_folder_id,
        dest_folder_path: body.dest_folder_path,
        new_label: body.new_label,
        new_edition: body.new_edition,
        new_tag_ids: body.new_tag_ids,
        move_files: body.move_files,
        collision_action: body.collision_action.into(),
        routing_mode: body.routing_mode,
        routed_by_rule_id: body.routed_by_rule_id,
    };

    let payload = serde_json::to_value(&move_req)
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("serialize target_move payload: {e}")))?;

    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_TARGET_MOVE.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some(target_move_dedup_key(id)),
            priority: 10,
            payload,
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;

    state
        .record_audit(
            Some(principal.user_id),
            "media.target_move_queued",
            None,
            &ctx,
            json!({
                "target_id": id,
                "dest_library_id": dest_library_id.as_i64(),
                "dest_root_folder_id": dest_root_folder_id.as_i64(),
                "dest_folder_path": dest_folder_path_audit,
                "move_files": move_files,
                "collision_action": collision_action_label,
                "replace_target_id": replace_target_id_audit,
                "job_id": enqueued.job_id.as_i64(),
            }),
        )
        .await;

    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}
