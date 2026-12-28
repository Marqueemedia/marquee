//! Atomic DB commit for target relocations (`commit_move_tx`), activity logs, and outbox events.
//!
//! Owns updating `version_targets`, `media_files`, tags, rollups, lifecycle hooks, and dual
//! media-server refresh outbox events. Does *not* perform filesystem I/O (`relocation::disk`).
//! Invariant: emits refresh events only when files moved or directory path changed; hooks run in TX.

use std::sync::Arc;

use chrono::Utc;
use marquee_domain::{
    LibraryId, QualityProfileId, RootFolderId, RoutingRuleId, VersionTargetId,
};
use sea_orm::sea_query::Expr;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};

use marquee_db::entities::{
    activity_history, libraries, media_files, version_target_tags, version_targets,
};
use marquee_db::{PgLockExt, acquire_tx_advisory_locks};
use marquee_db::rollups::{load_domain_quality_profile_in_tx, recompute_target_rollups};

use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::media_fs::{
    OUTBOX_TOPIC_MEDIA_SERVER_REFRESH, hash_dedup_key, resolve_target_dir_async,
};
use crate::outbox::{OutboxDispatcher, OutboxEventInput};
use super::disk::DiskTransferOutcome;
use crate::targets::types::MoveTargetRequest;
use crate::targets::validation::verify_tags_exist;
use crate::targets::TargetService;

use super::MovePreflight;

impl TargetService {
    pub(super) async fn commit_move_tx(
        &self,
        req: &MoveTargetRequest,
        plan: &MovePreflight,
        transfer: &DiskTransferOutcome,
        replaced_id: Option<VersionTargetId>,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        let ruleset = self.quality.compiled_ruleset().await?;
        let now = Utc::now().fixed_offset();
        let target_id = plan.target.id;
        let item_id = plan.target.media_item_id;
        let old_library_id = LibraryId::new(plan.target.library_id);
        let old_root_folder_id = RootFolderId::new(plan.target.root_folder_id);
        let old_folder_path = plan.target.folder_path.clone();
        let dest_folder_path = transfer
            .updated_standalone_folder_path
            .clone()
            .unwrap_or_else(|| plan.dest_folder_path.clone());
        let old_abs_dir_str = plan.old_target_dir.to_string_lossy().to_string();
        let new_abs_dir_str =
            resolve_target_dir_async(plan.dest_root_path.clone(), dest_folder_path.clone())
                .await
                .unwrap_or_else(|_| plan.dest_target_dir.clone())
                .to_string_lossy()
                .to_string();

        let dest_lib_id = plan.dest_library_id;
        let dest_rf_id = plan.dest_root_folder_id;
        let dest_label = plan.dest_label.clone();
        let dest_edition = plan.dest_edition.clone();
        let clean_tags = plan.clean_tags.clone();
        let updated_rel_paths = transfer.updated_rel_paths.clone();
        let files_moved = transfer.files_moved;
        let routing_mode_override = req.routing_mode;
        let routed_by_override = req.routed_by_rule_id;

        self.db
            .write_tx_retry(|tx| {
                let dest_folder_path = dest_folder_path.clone();
                let dest_label = dest_label.clone();
                let dest_edition = dest_edition.clone();
                let clean_tags = clean_tags.clone();
                let updated_rel_paths = updated_rel_paths.clone();
                let old_abs_dir_str = old_abs_dir_str.clone();
                let new_abs_dir_str = new_abs_dir_str.clone();
                let old_folder_path_c = old_folder_path.clone();
                let ruleset = Arc::clone(&ruleset);
                let target_hooks = self.target_hooks.clone();

                Box::pin(async move {
                    let emit_refresh = files_moved > 0 || old_abs_dir_str != new_abs_dir_str;
                    let old_refresh_dk =
                        emit_refresh.then(|| hash_dedup_key("ms_refresh:delete", &old_abs_dir_str));
                    let new_refresh_dk =
                        emit_refresh.then(|| hash_dedup_key("ms_refresh:import", &new_abs_dir_str));
                    if emit_refresh {
                        let mut advisory_keys = Vec::new();
                        if let Some(ref dk) = old_refresh_dk
                            && let Some(lk) = OutboxDispatcher::dedup_lock_key(
                                OUTBOX_TOPIC_MEDIA_SERVER_REFRESH,
                                Some(dk.as_str()),
                            )
                        {
                            advisory_keys.push(lk);
                        }
                        if let Some(ref dk) = new_refresh_dk
                            && let Some(lk) = OutboxDispatcher::dedup_lock_key(
                                OUTBOX_TOPIC_MEDIA_SERVER_REFRESH,
                                Some(dk.as_str()),
                            )
                        {
                            advisory_keys.push(lk);
                        }
                        let advisory_refs: Vec<&str> =
                            advisory_keys.iter().map(String::as_str).collect();
                        acquire_tx_advisory_locks(tx, &advisory_refs).await?;
                    }

                    // Canonical PG lock order: advisory locks -> libraries (sorted FOR SHARE) ->
                    // version_targets (sorted FOR UPDATE) BEFORE sidecar replacement hooks.
                    let mut lock_lib_ids = vec![old_library_id.as_i64(), dest_lib_id];
                    lock_lib_ids.sort_unstable();
                    lock_lib_ids.dedup();
                    let _ = libraries::Entity::find()
                        .filter(libraries::Column::Id.is_in(lock_lib_ids))
                        .order_by_asc(libraries::Column::Id)
                        .lock_shared_pg(tx)
                        .all(tx)
                        .await?;

                    let mut lock_target_ids = vec![target_id];
                    if let Some(rep_id) = replaced_id {
                        lock_target_ids.push(rep_id.as_i64());
                    }
                    lock_target_ids.sort_unstable();
                    lock_target_ids.dedup();
                    let locked_targets = version_targets::Entity::find()
                        .filter(version_targets::Column::Id.is_in(lock_target_ids))
                        .order_by_asc(version_targets::Column::Id)
                        .lock_exclusive_pg(tx)
                        .all(tx)
                        .await?;
                    let current = locked_targets
                        .into_iter()
                        .find(|t| t.id == target_id)
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("Version target {target_id} not found"))
                        })?;

                    if let Some(ref tids) = clean_tags {
                        verify_tags_exist(tx, tids).await?;
                    }

                    let mut hook_events = Vec::new();
                    if let Some(rep_id) = replaced_id {
                        for hook in &target_hooks {
                            hook_events.extend(
                                hook.on_target_replaced_tx(
                                    tx,
                                    rep_id,
                                    VersionTargetId::new(target_id),
                                    LibraryId::new(dest_lib_id),
                                )
                                .await?,
                            );
                        }
                        version_targets::Entity::delete_by_id(rep_id.as_i64())
                            .exec(tx)
                            .await?;
                    }

                    let effective_pid = current.quality_profile_id.map(QualityProfileId::new);
                    let profile = match effective_pid {
                        Some(pid) => load_domain_quality_profile_in_tx(tx, pid).await?,
                        None => None,
                    };

                    let mut active: version_targets::ActiveModel = current.into();
                    active.library_id = Set(dest_lib_id);
                    active.root_folder_id = Set(dest_rf_id);
                    active.folder_path = Set(dest_folder_path.clone());
                    active.label = Set(dest_label.clone());
                    active.edition = Set(dest_edition);
                    if let Some(rm) = routing_mode_override {
                        active.routing_mode = Set(rm.as_str().to_string());
                    }
                    if let Some(rb) = routed_by_override {
                        active.routed_by_rule_id = Set(rb.map(RoutingRuleId::as_i64));
                    }
                    active.updated_at = Set(now);
                    active.update(tx).await?;

                    if let Some(tids) = clean_tags {
                        use sea_orm::{QuerySelect, sea_query::OnConflict};
                        let existing_tags: std::collections::BTreeSet<i64> =
                            version_target_tags::Entity::find()
                                .select_only()
                                .column(version_target_tags::Column::TagId)
                                .filter(version_target_tags::Column::VersionTargetId.eq(target_id))
                                .into_tuple::<i64>()
                                .all(tx)
                                .await?
                                .into_iter()
                                .collect();
                        let desired_tags: std::collections::BTreeSet<i64> =
                            tids.into_iter().map(|t| t.as_i64()).collect();
                        let removed: Vec<i64> =
                            existing_tags.difference(&desired_tags).copied().collect();
                        for chunk in removed.chunks(400) {
                            version_target_tags::Entity::delete_many()
                                .filter(version_target_tags::Column::VersionTargetId.eq(target_id))
                                .filter(version_target_tags::Column::TagId.is_in(chunk.to_vec()))
                                .exec(tx)
                                .await?;
                        }
                        let added: Vec<version_target_tags::ActiveModel> = desired_tags
                            .difference(&existing_tags)
                            .copied()
                            .map(|tid| version_target_tags::ActiveModel {
                                version_target_id: Set(target_id),
                                tag_id: Set(tid),
                            })
                            .collect();
                        for chunk in added.chunks(400) {
                            match version_target_tags::Entity::insert_many(chunk.to_vec())
                                .on_conflict(
                                    OnConflict::columns([
                                        version_target_tags::Column::VersionTargetId,
                                        version_target_tags::Column::TagId,
                                    ])
                                    .do_nothing()
                                    .to_owned(),
                                )
                                .exec(tx)
                                .await
                            {
                                Ok(_) | Err(sea_orm::DbErr::RecordNotInserted) => {}
                                Err(e) => return Err(e.into()),
                            }
                        }
                    }

                    for (file_id, new_rel) in updated_rel_paths {
                        media_files::Entity::update_many()
                            .col_expr(media_files::Column::RelativePath, Expr::value(new_rel))
                            .filter(media_files::Column::Id.eq(file_id))
                            .exec(tx)
                            .await?;
                    }

                    recompute_target_rollups(
                        tx,
                        VersionTargetId::new(target_id),
                        profile.as_ref(),
                        Some(ruleset.as_ref()),
                    )
                    .await?;

                    if replaced_id.is_some() || old_library_id.as_i64() != dest_lib_id {
                        for hook in &target_hooks {
                            hook_events.extend(
                                hook.on_target_changed_tx(tx, VersionTargetId::new(target_id))
                                    .await?,
                            );
                        }
                    }

                    let details = serde_json::json!({
                        "old_library_id": old_library_id.as_i64(),
                        "new_library_id": dest_lib_id,
                        "old_root_folder_id": old_root_folder_id.as_i64(),
                        "new_root_folder_id": dest_rf_id,
                        "old_folder_path": old_folder_path_c,
                        "new_folder_path": dest_folder_path,
                        "label": dest_label,
                        "files_moved": files_moved,
                        "replaced_target_id": replaced_id.map(VersionTargetId::as_i64),
                        "routed_by_rule_id": routed_by_override.flatten().map(RoutingRuleId::as_i64),
                    });
                    activity_history::ActiveModel {
                        media_item_id: Set(Some(item_id)),
                        version_target_id: Set(Some(target_id)),
                        episode_id: Set(None),
                        event_type: Set("relocated".to_string()),
                        source_title: Set(dest_label.clone()),
                        quality: Set(None),
                        details_json: Set(details.to_string()),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    // Dual media-server refresh outbox events when path changed or files moved.
                    if emit_refresh {
                        OutboxDispatcher::enqueue_in_tx_debounced_unlocked(
                            tx,
                            OutboxEventInput {
                                topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                                dedup_key: old_refresh_dk,
                                payload: serde_json::json!({
                                    "event": "delete",
                                    "library_id": old_library_id,
                                    "media_item_id": item_id,
                                    "version_target_id": target_id,
                                    "path": old_abs_dir_str,
                                }),
                            },
                            crate::outbox::MEDIA_SERVER_REFRESH_DEBOUNCE_SECS,
                        )
                        .await?;

                        OutboxDispatcher::enqueue_in_tx_debounced_unlocked(
                            tx,
                            OutboxEventInput {
                                topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                                dedup_key: new_refresh_dk,
                                payload: serde_json::json!({
                                    "event": "import",
                                    "library_id": LibraryId::new(dest_lib_id),
                                    "media_item_id": item_id,
                                    "version_target_id": target_id,
                                    "path": new_abs_dir_str,
                                }),
                            },
                            crate::outbox::MEDIA_SERVER_REFRESH_DEBOUNCE_SECS,
                        )
                        .await?;
                    }

                    Ok::<_, CoreError>(hook_events)
                })
            })
            .await
    }
}
