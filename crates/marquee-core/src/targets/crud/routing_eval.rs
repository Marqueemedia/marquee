//! Read-only routing rule evaluation helpers for version target creation and retagging.
//!
//! Owns `evaluate_routing_suggestion_readonly` and `evaluate_retag_routing_suggestion`.
//! Does *not* own routing rule CRUD (`routing/`) or target relocation (`targets::relocation`).
//! Invariant: executes strictly against `ReadDb` and never mutates target rows.



use marquee_domain::{
    CollisionLevel, GenreId, MediaItemId, MediaType, QueueClass, RoutingStage, VersionTargetId,
};
use sea_orm::{
    ColumnTrait, EntityTrait, QueryFilter,
};

use marquee_db::entities::{
    media_item_genres, media_items,
};

use crate::error::CoreError;
use crate::jobs::{EnqueueJobRequest, target_move_dedup_key};
use crate::media_fs::load_media_management_config;
use crate::routing::{EvaluateRoutingInput, RoutingSuggestion};
use crate::targets::{JOB_TARGET_MOVE, TargetService};
use crate::targets::types::{
    MoveCollisionAction, MoveTargetRequest, VersionTargetDetail,
};


impl TargetService {
    /// Pure read-only routing suggestion check safe for both `GET` (`RoutingStage::Reconcile`)
    /// and retag updates (`RoutingStage::Retag`). Never performs DB writes.
    pub(super) async fn evaluate_routing_suggestion_readonly(
        &self,
        id: VersionTargetId,
        media_item_id: MediaItemId,
        detail: &VersionTargetDetail,
        stage: RoutingStage,
    ) -> Result<Option<(RoutingSuggestion, bool)>, CoreError> {
        let Some(ref routing) = self.routing else {
            return Ok(None);
        };
        let conn = self.db.read().conn();
        let Ok(Some(item)) = media_items::Entity::find_by_id(media_item_id.as_i64())
            .one(conn)
            .await
        else {
            return Ok(None);
        };

        let media_type = item
            .media_type
            .parse::<MediaType>()
            .unwrap_or(MediaType::Movie);
        let genre_ids: Vec<GenreId> = media_item_genres::Entity::find()
            .filter(media_item_genres::Column::MediaItemId.eq(item.id))
            .all(conn)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|g| GenreId::new(g.genre_id))
            .collect();

        let Ok(eval_out) = routing
            .evaluate_for_context(EvaluateRoutingInput {
                stage,
                media_type,
                media_item_id: Some(media_item_id),
                moving_target_id: Some(id),
                tag_ids: detail.summary.tag_ids.clone(),
                genre_ids,
                quality_profile_id: detail.summary.quality_profile_id,
                has_file: detail.summary.file_count > 0,
                file_resolution: detail.summary.best_resolution.clone(),
                file_hdr_format: detail.summary.best_hdr.clone(),
                content_rating: item.content_rating.clone(),
                original_language: item.original_language.clone(),
                edition: detail.summary.edition.clone(),
                proposed_folder_path: Some(detail.summary.folder_path.clone()),
                proposed_label: Some(detail.summary.label.clone()),
            })
            .await
        else {
            return Ok(None);
        };

        let (Some(rule_id), Some(rule_name), Some(dest_lib_id), Some(dest_rf_id)) = (
            eval_out.evaluation.matched_rule_id,
            eval_out.evaluation.matched_rule_name.clone(),
            eval_out.evaluation.target_library_id,
            eval_out.evaluation.target_root_folder_id,
        ) else {
            return Ok(None);
        };
        if dest_lib_id == detail.summary.library_id && dest_rf_id == detail.summary.root_folder_id {
            return Ok(None);
        }

        let collision_level = eval_out
            .collision
            .as_ref()
            .map(|c| c.level)
            .unwrap_or(CollisionLevel::None);
        let suggested_label = eval_out
            .collision
            .as_ref()
            .and_then(|c| c.suggested_label.clone())
            .or_else(|| {
                let proposed = marquee_domain::resolve_proposed_label(
                    eval_out.evaluation.default_label.as_deref(),
                    eval_out.resolved_label.as_deref(),
                    Some(&detail.summary.label),
                    true,
                );
                (proposed != detail.summary.label).then_some(proposed)
            });
        let suggested_folder_path = eval_out
            .collision
            .as_ref()
            .and_then(|c| c.suggested_folder_path.clone());

        Ok(Some((
            RoutingSuggestion {
                matched_rule_id: rule_id,
                matched_rule_name: rule_name,
                dest_library_id: dest_lib_id,
                dest_library_name: eval_out.target_library_name.unwrap_or_default(),
                dest_root_folder_id: dest_rf_id,
                dest_root_folder_path: eval_out.target_root_folder_path.unwrap_or_default(),
                suggested_label,
                suggested_folder_path,
                collision_level,
                auto_move_job_id: None,
            },
            eval_out.evaluation.auto_move_on_retag,
        )))
    }

    pub(super) async fn evaluate_retag_routing_suggestion(
        &self,
        id: VersionTargetId,
        media_item_id: MediaItemId,
        detail: &VersionTargetDetail,
        allow_auto_move: bool,
    ) -> Result<Option<RoutingSuggestion>, CoreError> {
        let Some((mut suggestion, auto_move_on_retag)) = self
            .evaluate_routing_suggestion_readonly(id, media_item_id, detail, RoutingStage::Retag)
            .await?
        else {
            return Ok(None);
        };

        let cfg = load_media_management_config(&self.config_store).await?;
        if allow_auto_move
            && auto_move_on_retag
            && !cfg.read_only_mode
            && suggestion.collision_level == CollisionLevel::None
            && let Some(ref jobs) = self.jobs
        {
            let move_req = MoveTargetRequest {
                version_target_id: id,
                dest_library_id: suggestion.dest_library_id,
                dest_root_folder_id: suggestion.dest_root_folder_id,
                dest_folder_path: None,
                new_label: suggestion.suggested_label.clone(),
                new_edition: None,
                new_tag_ids: None,
                move_files: true,
                collision_action: MoveCollisionAction::Fail,
                routing_mode: None,
                routed_by_rule_id: Some(Some(suggestion.matched_rule_id)),
            };
            if let Ok(payload) = serde_json::to_value(&move_req)
                && let Ok(enqueued) = jobs
                    .enqueue(EnqueueJobRequest {
                        kind: JOB_TARGET_MOVE.to_string(),
                        queue_class: QueueClass::DiskIo,
                        dedup_key: Some(target_move_dedup_key(id.as_i64())),
                        priority: 0,
                        payload,
                        max_attempts: 1,
                        created_by_user_id: None,
                    })
                    .await
                && !enqueued.deduplicated
            {
                suggestion.auto_move_job_id = Some(enqueued.job_id);
            }
        }

        Ok(Some(suggestion))
    }
}
