//! Cross-library version target move HTTP handler (`POST /targets/{id}/move`).
//!
//! Validates IDs/bounds/paths, enforces `library.delete` on `ReplaceExisting` collisions,
//! runs read-only relocation preflight, rejects conflicting in-flight moves with `409 Conflict`,
//! enqueues `JOB_TARGET_MOVE`, and emits audit entries.
//! Does *not* execute file moves inline (handled asynchronously by `marquee-core::targets`).

use std::path::{Component, Path as FsPath};
use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use marquee_core::jobs::target_move_dedup_key;
use marquee_core::{CoreError, EnqueueJobRequest, JOB_TARGET_MOVE, MoveTargetRequest};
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
        (status = 409, description = "Conflict", body = ErrorEnvelope),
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
    if id <= 0 {
        return Err(ApiError::validation("id", "Target ID must be a positive integer"));
    }
    if body.dest_library_id.as_i64() <= 0 {
        return Err(ApiError::validation(
            "dest_library_id",
            "dest_library_id must be a positive integer",
        ));
    }
    if body.dest_root_folder_id.as_i64() <= 0 {
        return Err(ApiError::validation(
            "dest_root_folder_id",
            "dest_root_folder_id must be a positive integer",
        ));
    }
    if let Some(ref tags) = body.new_tag_ids {
        validate_vec_bound("new_tag_ids", tags.len(), MAX_TAG_IDS)?;
        if tags.iter().any(|t| t.as_i64() <= 0) {
            return Err(ApiError::validation(
                "new_tag_ids",
                "new_tag_ids must contain only positive integers",
            ));
        }
    }
    if let Some(Some(rid)) = body.routed_by_rule_id
        && rid.as_i64() <= 0
    {
        return Err(ApiError::validation(
            "routed_by_rule_id",
            "routed_by_rule_id must be a positive integer",
        ));
    }
    if let Some(ref label) = body.new_label {
        let trimmed = label.trim();
        if trimmed.is_empty()
            || trimmed.chars().count() > 64
            || trimmed.chars().any(char::is_control)
        {
            return Err(ApiError::validation(
                "new_label",
                "new_label must be 1..=64 printable characters",
            ));
        }
    }
    if let Some(Some(ref edition)) = body.new_edition
        && (edition.chars().count() > 128 || edition.chars().any(char::is_control))
    {
        return Err(ApiError::validation(
            "new_edition",
            "new_edition must be at most 128 printable characters",
        ));
    }
    if let Some(ref dest_path) = body.dest_folder_path
        && (dest_path.trim().is_empty()
            || dest_path.chars().count() > 512
            || dest_path.chars().any(char::is_control)
            || dest_path.split(['/', '\\']).any(|seg| seg == "..")
            || FsPath::new(dest_path)
                .components()
                .any(|c| matches!(c, Component::ParentDir)))
    {
        return Err(ApiError::validation(
            "dest_folder_path",
            "dest_folder_path must be 1..=512 characters without control characters or '..' segments",
        ));
    }

    let target_id = VersionTargetId::new(id);
    let (collision_action_label, replace_target_id_audit) = match &body.collision_action {
        MoveCollisionActionBody::Fail => ("fail", None),
        MoveCollisionActionBody::KeepBoth => ("keep_both", None),
        MoveCollisionActionBody::ReplaceExisting { replace_target_id } => {
            principal.require_permission("library.delete")?;
            if replace_target_id.as_i64() <= 0 {
                return Err(ApiError::validation(
                    "collision_action",
                    "replace_target_id must be a positive integer",
                ));
            }
            if *replace_target_id == target_id {
                return Err(ApiError::validation(
                    "collision_action",
                    "replace_target_id cannot be the same as the source target ID",
                ));
            }
            ("replace_existing", Some(replace_target_id.as_i64()))
        }
    };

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

    // Run full read-only preflight before enqueueing so invalid/colliding/read-only moves
    // return 400/403/404/409 synchronously instead of queuing doomed background jobs.
    state
        .runtime
        .targets
        .preflight_move_check(&move_req, &CancellationToken::new())
        .await?;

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

    if enqueued.deduplicated {
        return Err(ApiError::from(CoreError::Conflict(
            "A move job is already queued or running for this target".to_string(),
        )));
    }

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
