//! Atomic DB commit for target relocations (`commit_move_tx`), activity logs, and outbox events.
//!
//! Owns updating `version_targets`, `media_files` (2-phase unique-safe renames), tags, rollups,
//! lifecycle hooks, and media-server refresh outbox events. Does *not* perform filesystem I/O
//! (`relocation::disk`).
//! Invariants: single upfront `acquire_tx_advisory_locks` call (folder + outbox keys), canonical
//! PG lock order (`libraries -> root_folders -> tags -> rules -> version_targets`), in-TX
//! staleness/download/collision re-checks, and pre-move tag snapshots for `"delete"` refreshes.

use std::collections::BTreeSet;
use std::sync::Arc;

use chrono::Utc;
use marquee_domain::routing::assess_target_collision;
use marquee_domain::{
    CollisionLevel, LibraryId, QualityProfileId, RootFolderId, RoutingRuleId,
    VersionFolderLayout, VersionTargetId,
};
use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};
use uuid::Uuid;

use marquee_db::entities::{
    activity_history, libraries, library_routing_rules, media_files, root_folders,
    tracked_downloads, version_target_tags, version_targets,
};
use marquee_db::rollups::{load_domain_quality_profile_in_tx, recompute_target_rollups};
use marquee_db::{PgLockExt, acquire_tx_advisory_locks};

use super::disk::DiskTransferOutcome;
use super::{
    MOVE_BLOCKING_DOWNLOAD_STATES, MovePreflight, REPLACE_BLOCKING_DOWNLOAD_STATES,
    sibling_to_info,
};
use crate::error::{CoreError, is_foreign_key_violation, is_unique_violation};
use crate::events::DomainEvent;
use crate::media_fs::{
    OUTBOX_TOPIC_MEDIA_SERVER_REFRESH, hash_dedup_key, resolve_target_dir_async,
};
use crate::outbox::{OutboxDispatcher, OutboxEventInput};
use crate::targets::TargetService;
use crate::targets::types::MoveTargetRequest;
use crate::targets::validation::{canonical_relative_folder_key, verify_and_lock_tags_exist_tx};

impl TargetService {
    pub(super) async fn commit_move_tx(
        &self,
        req: &MoveTargetRequest,
        plan: &MovePreflight,
        transfer: &DiskTransferOutcome,
        replaced_id: Option<VersionTargetId>,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        let ruleset = self.quality.compiled_ruleset().await?;
        let version_layout = match &self.routing {
            Some(r) => r.get_settings().await?.folder_layout,
            None => VersionFolderLayout::SharedFolder,
        };
        let now = Utc::now().fixed_offset();
        let target_id = plan.target.id;
        let item_id = plan.target.media_item_id;
        let item_media_type = plan.item_media_type.clone();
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

        let (rep_rf_id, rep_lib_id, rep_has_files, rep_abs_dir_str) =
            match plan.replaced_target.as_ref() {
                Some(rep) => {
                    let abs = resolve_target_dir_async(
                        std::path::PathBuf::from(&rep.root_folder.path),
                        rep.target.folder_path.clone(),
                    )
                    .await
                    .ok()
                    .map(|p| p.to_string_lossy().to_string());
                    (
                        Some(rep.root_folder.id),
                        Some(rep.target.library_id),
                        !rep.files.is_empty(),
                        abs,
                    )
                }
                None => (None, None, false, None),
            };

        let dest_lib_id = plan.dest_library_id;
        let dest_rf_id = plan.dest_root_folder_id;
        let dest_root_path_str = plan.dest_root_path.to_string_lossy().to_string();
        let canon_dest_folder =
            canonical_relative_folder_key(&dest_folder_path, &dest_root_path_str);
        let dest_label = plan.dest_label.clone();
        let dest_edition = plan.dest_edition.clone();
        let clean_tags = plan.clean_tags.clone();
        let updated_rel_paths = transfer.updated_rel_paths.clone();
        let skipped_sidecar_names = transfer.skipped_sidecar_names.clone();
        let files_moved = transfer.files_moved;
        let routing_mode_override = req.routing_mode;
        let routed_by_override = req.routed_by_rule_id;

        let emit_move_refresh = files_moved > 0 || old_abs_dir_str != new_abs_dir_str;
        let emit_rep_delete = rep_abs_dir_str.as_ref().is_some_and(|rep_dir| {
            // When `files_moved == 0` (e.g., 0-file target or `move_files = false`), a replaced
            // sibling with files in `new_abs_dir_str` still loses its files during cleanup.
            if rep_has_files && files_moved == 0 && rep_dir == &new_abs_dir_str {
                return true;
            }
            (rep_has_files || rep_dir != &old_abs_dir_str)
                && rep_dir != &new_abs_dir_str
                && (!emit_move_refresh || rep_dir != &old_abs_dir_str)
        });

        self.db
            .write_tx_retry(|tx| {
                let dest_folder_path = dest_folder_path.clone();
                let dest_label = dest_label.clone();
                let dest_edition = dest_edition.clone();
                let clean_tags = clean_tags.clone();
                let updated_rel_paths = updated_rel_paths.clone();
                let skipped_sidecar_names = skipped_sidecar_names.clone();
                let old_abs_dir_str = old_abs_dir_str.clone();
                let new_abs_dir_str = new_abs_dir_str.clone();
                let rep_abs_dir_str = rep_abs_dir_str.clone();
                let old_folder_path_c = old_folder_path.clone();
                let item_media_type = item_media_type.clone();
                let canon_dest_folder = canon_dest_folder.clone();
                let ruleset = Arc::clone(&ruleset);
                let target_hooks = self.target_hooks.clone();
                let file_hooks = self.file_hooks.clone();

                Box::pin(async move {
                    let old_refresh_dk = emit_move_refresh
                        .then(|| hash_dedup_key("ms_refresh:delete", &old_abs_dir_str));
                    let new_refresh_dk = emit_move_refresh
                        .then(|| hash_dedup_key("ms_refresh:import", &new_abs_dir_str));
                    let rep_refresh_dk = if emit_rep_delete {
                        rep_abs_dir_str
                            .as_deref()
                            .map(|p| hash_dedup_key("ms_refresh:delete", p))
                    } else {
                        None
                    };

                    // 1. Single upfront advisory-lock acquisition (folder lock + outbox dedup keys).
                    let mut advisory_keys =
                        vec![format!("target:folder:{dest_rf_id}:{canon_dest_folder}")];
                    for dk in [&old_refresh_dk, &new_refresh_dk, &rep_refresh_dk] {
                        if let Some(dk) = dk
                            && let Some(lk) = OutboxDispatcher::dedup_lock_key(
                                OUTBOX_TOPIC_MEDIA_SERVER_REFRESH,
                                Some(dk.as_str()),
                            )
                        {
                            advisory_keys.push(lk);
                        }
                    }
                    let advisory_refs: Vec<&str> =
                        advisory_keys.iter().map(String::as_str).collect();
                    acquire_tx_advisory_locks(tx, &advisory_refs).await?;

                    // 2. Canonical PG lock order:
                    //    libraries (FOR SHARE) -> root_folders (FOR SHARE) -> tags (FOR SHARE) ->
                    //    library_routing_rules (FOR SHARE) -> version_targets (FOR UPDATE).
                    let mut lock_lib_ids = vec![old_library_id.as_i64(), dest_lib_id];
                    if let Some(rl) = rep_lib_id {
                        lock_lib_ids.push(rl);
                    }
                    lock_lib_ids.sort_unstable();
                    lock_lib_ids.dedup();
                    let locked_libs = libraries::Entity::find()
                        .filter(libraries::Column::Id.is_in(lock_lib_ids))
                        .order_by_asc(libraries::Column::Id)
                        .lock_shared_pg(tx)
                        .all(tx)
                        .await?;
                    let dest_lib = locked_libs
                        .iter()
                        .find(|l| l.id == dest_lib_id)
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("Library {dest_lib_id} not found"))
                        })?;
                    if dest_lib.media_type != item_media_type {
                        return Err(CoreError::Conflict(
                            "Destination library media_type changed concurrently".to_string(),
                        ));
                    }

                    let mut lock_rf_ids = vec![old_root_folder_id.as_i64(), dest_rf_id];
                    if let Some(rrf) = rep_rf_id {
                        lock_rf_ids.push(rrf);
                    }
                    lock_rf_ids.sort_unstable();
                    lock_rf_ids.dedup();
                    let locked_rfs = root_folders::Entity::find()
                        .filter(root_folders::Column::Id.is_in(lock_rf_ids))
                        .order_by_asc(root_folders::Column::Id)
                        .lock_shared_pg(tx)
                        .all(tx)
                        .await?;
                    let dest_rf = locked_rfs
                        .iter()
                        .find(|r| r.id == dest_rf_id)
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("Root folder {dest_rf_id} not found"))
                        })?;
                    if dest_rf.library_id != dest_lib_id {
                        return Err(CoreError::Conflict(
                            "Destination root folder no longer belongs to destination library"
                                .to_string(),
                        ));
                    }

                    if let Some(ref tids) = clean_tags {
                        verify_and_lock_tags_exist_tx(tx, tids).await?;
                    }

                    if let Some(Some(rid)) = routed_by_override {
                        let exists = library_routing_rules::Entity::find_by_id(rid.as_i64())
                            .lock_shared_pg(tx)
                            .one(tx)
                            .await?
                            .is_some();
                        if !exists {
                            return Err(CoreError::NotFound(format!(
                                "Routing rule {} not found",
                                rid.as_i64()
                            )));
                        }
                    }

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
                        .iter()
                        .find(|t| t.id == target_id)
                        .cloned()
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("Version target {target_id} not found"))
                        })?;

                    // 3. Re-verify preflight state wasn't invalidated during disk transfer.
                    if current.media_item_id != item_id
                        || current.library_id != old_library_id.as_i64()
                        || current.root_folder_id != old_root_folder_id.as_i64()
                        || current.folder_path != old_folder_path_c
                    {
                        return Err(CoreError::Conflict(
                            "Target was modified concurrently during relocation".to_string(),
                        ));
                    }

                    if let Some(rep_id) = replaced_id {
                        let Some(rep_row) =
                            locked_targets.iter().find(|t| t.id == rep_id.as_i64())
                        else {
                            return Err(CoreError::Conflict(
                                "Replacement target was deleted concurrently during relocation"
                                    .to_string(),
                            ));
                        };
                        if rep_row.media_item_id != item_id || rep_row.library_id != dest_lib_id {
                            return Err(CoreError::Conflict(
                                "Replacement target changed concurrently during relocation"
                                    .to_string(),
                            ));
                        }
                    }

                    // Re-verify active downloads inside TX so concurrent imports/grabs fail safe.
                    let moving_active = tracked_downloads::Entity::find()
                        .filter(tracked_downloads::Column::VersionTargetId.eq(target_id))
                        .filter(
                            tracked_downloads::Column::State.is_in(MOVE_BLOCKING_DOWNLOAD_STATES),
                        )
                        .count(tx)
                        .await?;
                    if moving_active > 0 {
                        return Err(CoreError::Conflict(
                            "Cannot move version target while an import or relocation is in progress"
                                .to_string(),
                        ));
                    }
                    if let Some(rep_id) = replaced_id {
                        let rep_active = tracked_downloads::Entity::find()
                            .filter(
                                tracked_downloads::Column::VersionTargetId.eq(rep_id.as_i64()),
                            )
                            .filter(
                                tracked_downloads::Column::State
                                    .is_in(REPLACE_BLOCKING_DOWNLOAD_STATES),
                            )
                            .count(tx)
                            .await?;
                        if rep_active > 0 {
                            return Err(CoreError::Conflict(format!(
                                "Cannot replace destination target {} while an active or queued download exists",
                                rep_id.as_i64()
                            )));
                        }
                    }

                    // Re-check sibling & cross-item folder collisions against live DB state.
                    let mut exclude_ids = vec![target_id];
                    if let Some(rep_id) = replaced_id {
                        exclude_ids.push(rep_id.as_i64());
                    }
                    let live_siblings = version_targets::Entity::find()
                        .filter(version_targets::Column::MediaItemId.eq(item_id))
                        .filter(version_targets::Column::LibraryId.eq(dest_lib_id))
                        .filter(version_targets::Column::Id.is_not_in(exclude_ids))
                        .all(tx)
                        .await?;
                    let sib_infos: Vec<_> = live_siblings.iter().map(sibling_to_info).collect();
                    let live_collision = assess_target_collision(
                        &sib_infos,
                        Some(VersionTargetId::new(target_id)),
                        RootFolderId::new(dest_rf_id),
                        Some(dest_rf.path.as_str()),
                        &dest_folder_path,
                        &dest_label,
                        dest_edition.as_deref(),
                        version_layout,
                    );
                    if live_collision.level == CollisionLevel::PathOrLabelCollision {
                        return Err(CoreError::Conflict(
                            "Destination label or folder path collided concurrently with another sibling target"
                                .to_string(),
                        ));
                    }
                    let live_foreign = version_targets::Entity::find()
                        .filter(version_targets::Column::RootFolderId.eq(dest_rf_id))
                        .filter(version_targets::Column::MediaItemId.ne(item_id))
                        .all(tx)
                        .await?;
                    if live_foreign.iter().any(|other| {
                        canonical_relative_folder_key(&other.folder_path, &dest_rf.path)
                            == canon_dest_folder
                    }) {
                        return Err(CoreError::Conflict(
                            "Destination folder is already owned by a different media item"
                                .to_string(),
                        ));
                    }

                    // Snapshot pre-move tag IDs for outbox delete refreshes before mutating/deleting.
                    let old_tag_ids: Vec<i64> = version_target_tags::Entity::find()
                        .select_only()
                        .column(version_target_tags::Column::TagId)
                        .filter(version_target_tags::Column::VersionTargetId.eq(target_id))
                        .order_by_asc(version_target_tags::Column::TagId)
                        .into_tuple::<i64>()
                        .all(tx)
                        .await?;
                    let rep_tag_ids: Vec<i64> = if let Some(rep_id) = replaced_id {
                        version_target_tags::Entity::find()
                            .select_only()
                            .column(version_target_tags::Column::TagId)
                            .filter(
                                version_target_tags::Column::VersionTargetId.eq(rep_id.as_i64()),
                            )
                            .order_by_asc(version_target_tags::Column::TagId)
                            .into_tuple::<i64>()
                            .all(tx)
                            .await?
                    } else {
                        Vec::new()
                    };

                    // Relink sidecar rows before deleting replaced target (so ON DELETE SET NULL
                    // never clears links), but defer full reconciliation until AFTER target update.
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
                    if let Err(db_err) = active.update(tx).await {
                        if is_unique_violation(&db_err) || is_foreign_key_violation(&db_err) {
                            return Err(CoreError::Conflict(
                                "Target relocation conflicted with a concurrent database change"
                                    .to_string(),
                            ));
                        }
                        return Err(db_err.into());
                    }

                    if let Some(tids) = clean_tags {
                        let existing_tags: BTreeSet<i64> = old_tag_ids.iter().copied().collect();
                        let desired_tags: BTreeSet<i64> =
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

                    // 2-phase relative_path updates so chain renames (`A.mkv` -> `B.mkv`, `B.mkv` -> `C.mkv`)
                    // never trip `uq_media_files_target_path`.
                    if !updated_rel_paths.is_empty() {
                        let reloc_file_ids: Vec<i64> =
                            updated_rel_paths.iter().map(|(fid, _)| *fid).collect();
                        let old_rel_paths: std::collections::HashMap<i64, String> =
                            media_files::Entity::find()
                                .filter(media_files::Column::VersionTargetId.eq(target_id))
                                .filter(media_files::Column::Id.is_in(reloc_file_ids))
                                .all(tx)
                                .await?
                                .into_iter()
                                .map(|mf| (mf.id, mf.relative_path))
                                .collect();
                        for (file_id, _) in &updated_rel_paths {
                            let tmp_rel =
                                format!(".marquee-reloc-tmp-{file_id}-{}", Uuid::new_v4().simple());
                            media_files::Entity::update_many()
                                .col_expr(media_files::Column::RelativePath, Expr::value(tmp_rel))
                                .filter(media_files::Column::Id.eq(*file_id))
                                .filter(media_files::Column::VersionTargetId.eq(target_id))
                                .exec(tx)
                                .await?;
                        }
                        for (file_id, new_rel) in &updated_rel_paths {
                            let res = media_files::Entity::update_many()
                                .col_expr(
                                    media_files::Column::RelativePath,
                                    Expr::value(new_rel.clone()),
                                )
                                .filter(media_files::Column::Id.eq(*file_id))
                                .filter(media_files::Column::VersionTargetId.eq(target_id))
                                .exec(tx)
                                .await;
                            if let Err(db_err) = res {
                                if is_unique_violation(&db_err) {
                                    return Err(CoreError::Conflict(
                                        "Destination file path conflicts with an existing tracked file on this target"
                                            .to_string(),
                                    ));
                                }
                                return Err(db_err.into());
                            }
                            if let Some(old_rel) = old_rel_paths.get(file_id)
                                && old_rel != new_rel
                            {
                                for hook in &file_hooks {
                                    hook_events.extend(
                                        hook.on_file_relocated_with_skipped_tx(
                                            tx,
                                            marquee_domain::MediaFileId::new(*file_id),
                                            old_rel,
                                            new_rel,
                                            &skipped_sidecar_names,
                                        )
                                        .await?,
                                    );
                                }
                            }
                        }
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

                    if emit_move_refresh {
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
                                    "tag_ids": old_tag_ids,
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

                    if emit_rep_delete
                        && let (Some(rep_dir), Some(rep_lib)) = (rep_abs_dir_str, rep_lib_id)
                    {
                        OutboxDispatcher::enqueue_in_tx_debounced_unlocked(
                            tx,
                            OutboxEventInput {
                                topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                                dedup_key: rep_refresh_dk,
                                payload: serde_json::json!({
                                    "event": "delete",
                                    "library_id": LibraryId::new(rep_lib),
                                    "media_item_id": item_id,
                                    "version_target_id": replaced_id.map(VersionTargetId::as_i64),
                                    "path": rep_dir,
                                    "tag_ids": rep_tag_ids,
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
