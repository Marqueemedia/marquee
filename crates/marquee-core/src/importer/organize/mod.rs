//! Single-target and bulk file rename/organize engine (`ImportService::apply_organize`).
//!
//! Owns `PlannedOrganizeMove`, `apply_organize`, `apply_organize_locked_target`, and
//! `commit_organize_tx`, wiring `preview`, `bulk`, and `fs_ops` submodules. Does *not* own
//! naming template expansion (`importer::naming`) or job scheduling (`importer::jobs`).
//! Invariants: acquires per-target locks *before* loading context, runs FS moves outside write TXs,
//! verifies ownership/`old_rel` inside `commit_organize_tx`, and refreshes both old and new parent dirs.

mod bulk;
mod fs_ops;
mod preview;

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use chrono::Utc;
use marquee_db::entities::{activity_history, media_files, version_targets};
use marquee_db::{PgLockExt, acquire_tx_advisory_locks};
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::{
    ActivityEventType, LibraryId, MediaFileId, MediaItemId, QualityProfileId, VersionTargetId,
};
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use serde_json::json;
use uuid::Uuid;

use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::media_fs::{
    OUTBOX_TOPIC_MEDIA_SERVER_REFRESH, OUTBOX_TOPIC_NOTIFICATION_DISPATCH, hash_dedup_key,
    load_media_management_config, prune_empty_dirs_up_to,
};
use crate::outbox::{MEDIA_SERVER_REFRESH_DEBOUNCE_SECS, OutboxDispatcher, OutboxEventInput};

use super::transfer::append_rollback_warning;
use super::{
    ImportService, OrganizeApplyReport, OrganizePreviewItem, TargetImportContext,
};

use self::fs_ops::{
    build_reverse_rollback_moves, plan_and_execute_organize_moves,
    relocate_matching_sidecars_batch, rollback_two_phase,
};
use self::preview::compute_organize_preview_items;

#[derive(Clone)]
pub(super) struct PlannedOrganizeMove {
    pub(super) media_file_id: i64,
    pub(super) old_rel: String,
    pub(super) new_rel: String,
    pub(super) src_abs: PathBuf,
    pub(super) tmp_abs: PathBuf,
    pub(super) dest_abs: PathBuf,
    pub(super) old_parent_str: String,
    pub(super) dest_parent_str: String,
}

impl ImportService {
    /// Executes organize moves for a target whose `target_locks` guard is **already held**
    /// by the caller and whose `ctx` and `preview` were freshly loaded under that lock.
    pub(super) async fn apply_organize_locked_target(
        &self,
        ctx: &TargetImportContext,
        preview: Vec<OrganizePreviewItem>,
        cfg: &MediaManagementConfig,
        enqueue_per_file_refresh: bool,
        emit_media_updated: bool,
        bulk_refresh_root: Option<&str>,
    ) -> Result<OrganizeApplyReport, CoreError> {
        let root_path = PathBuf::from(&ctx.root_folder.path);
        let folder_rel = ctx.target.folder_path.clone();

        let preview_clone = preview.clone();
        let root_clone = root_path.clone();
        let cfg_clone = cfg.clone();
        let (planned_moves, initial_skipped, updated_standalone_folder_path) =
            tokio::task::spawn_blocking(move || {
                plan_and_execute_organize_moves(&root_clone, &folder_rel, preview_clone, &cfg_clone)
            })
            .await
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Organize rename panicked: {e}")))??;

        let mut renamed_count = 0usize;
        let skipped_count = initial_skipped;

        let mut report_items = preview;
        if !planned_moves.is_empty() {
            for mv in &planned_moves {
                if let Some(item) = report_items
                    .iter_mut()
                    .find(|i| i.media_file_id.as_i64() == mv.media_file_id)
                {
                    item.proposed_relative_path = mv.new_rel.clone();
                }
            }
            let db_res = self
                .commit_organize_tx(
                    ctx.target.id,
                    ctx.media_item.id,
                    ctx.target.library_id,
                    &ctx.media_item.title,
                    &planned_moves,
                    updated_standalone_folder_path.as_deref(),
                    enqueue_per_file_refresh,
                    bulk_refresh_root,
                )
                .await;

            let hook_events = match db_res {
                Ok(evs) => evs,
                Err(err) => {
                    let rollback_moves = build_reverse_rollback_moves(&planned_moves);
                    let rollback_failures = tokio::task::spawn_blocking(move || {
                        rollback_two_phase(&rollback_moves)
                    })
                    .await
                    .unwrap_or_else(|join_err| vec![format!("rollback task panicked: {join_err}")]);
                    return Err(append_rollback_warning(err, &rollback_failures));
                }
            };
            for ev in hook_events {
                self.events.publish(ev);
            }

            renamed_count = planned_moves.len();
            let post_moves = planned_moves;
            let root_buf = root_path.clone();
            let post_cfg = cfg.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let perms = post_cfg
                    .set_permissions
                    .then_some((post_cfg.chmod_folder.as_str(), post_cfg.chmod_file.as_str()));
                let chown_group = post_cfg
                    .chown_group
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                relocate_matching_sidecars_batch(&root_buf, &post_moves, &post_cfg, perms, chown_group);
                if post_cfg.delete_empty_folders {
                    for mv in &post_moves {
                        if let Some(old_parent) = mv.src_abs.parent() {
                            prune_empty_dirs_up_to(old_parent, &root_buf);
                        }
                    }
                }
            })
            .await;
        }

        if emit_media_updated && renamed_count > 0 {
            self.events.publish(DomainEvent::MediaUpdated {
                media_item_id: MediaItemId::new(ctx.media_item.id),
                reason: "media.organized".to_string(),
            });
        }

        Ok(OrganizeApplyReport {
            target_id: VersionTargetId::new(ctx.target.id),
            renamed_count,
            skipped_count,
            items: report_items,
        })
    }

    pub async fn apply_organize(
        &self,
        target_id: VersionTargetId,
    ) -> Result<OrganizeApplyReport, CoreError> {
        self.apply_organize_filtered(target_id, None).await
    }

    /// Executes organize moves for `target_id`, optionally restricting to `file_ids`.
    pub async fn apply_organize_filtered(
        &self,
        target_id: VersionTargetId,
        file_ids: Option<&HashSet<MediaFileId>>,
    ) -> Result<OrganizeApplyReport, CoreError> {
        let cfg = load_media_management_config(&self.config_store).await?;
        if cfg.read_only_mode {
            return Err(CoreError::Forbidden(
                "Read-Only Safe Mode is enabled; organize renames are blocked".to_string(),
            ));
        }

        // Acquire the per-target lock BEFORE loading context and computing the preview
        // so concurrent imports/relocations/scans cannot race with organize planning.
        let _target_lock = self.target_locks.lock_target(target_id).await;

        let mut preview_cfg = cfg.clone();
        preview_cfg.rename_movies = true;
        preview_cfg.rename_episodes = true;

        let ctx = self.load_target_context(target_id).await?;
        let profile = match ctx.target.quality_profile_id {
            Some(pid) => Some(
                self.quality
                    .get_effective_domain_profile(QualityProfileId::new(pid))
                    .await?,
            ),
            None => None,
        };
        let ruleset = self.quality.compiled_ruleset().await?;
        let bad_groups = self.quality.active_bad_groups().await;
        let mut preview = compute_organize_preview_items(
            &preview_cfg,
            &ctx,
            profile.as_ref(),
            ruleset.as_ref(),
            &bad_groups,
        );
        if let Some(allowed) = file_ids {
            let existing_ids: HashSet<i64> = ctx.existing_files.iter().map(|f| f.id).collect();
            for fid in allowed {
                if fid.as_i64() <= 0 {
                    return Err(CoreError::validation(
                        "file_ids entries must be positive integers",
                        Some("file_ids"),
                    ));
                }
                if !existing_ids.contains(&fid.as_i64()) {
                    return Err(CoreError::NotFound(format!(
                        "Media file {} not found on version target {}",
                        fid.as_i64(),
                        target_id.as_i64()
                    )));
                }
            }
            preview.retain(|item| allowed.contains(&item.media_file_id));
        }

        self.apply_organize_locked_target(&ctx, preview, &cfg, true, true, None)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn commit_organize_tx(
        &self,
        target_id_i64: i64,
        media_item_id: i64,
        library_id: i64,
        media_title: &str,
        planned_moves: &[PlannedOrganizeMove],
        updated_standalone_folder_path: Option<&str>,
        enqueue_media_server_refresh: bool,
        bulk_refresh_root: Option<&str>,
    ) -> Result<Vec<DomainEvent>, CoreError> {
        let now = Utc::now().fixed_offset();
        let mut moves_for_tx = planned_moves.to_vec();
        moves_for_tx.sort_by_key(|mv| mv.media_file_id);
        let standalone_path = updated_standalone_folder_path.map(str::to_string);
        let title_owned = media_title.to_string();
        let mut refresh_dirs_pre: BTreeSet<String> = BTreeSet::new();
        let mut refresh_entries_pre: Vec<(String, String)> = Vec::new();
        if enqueue_media_server_refresh {
            for mv in &moves_for_tx {
                refresh_dirs_pre.insert(mv.dest_parent_str.clone());
                if mv.old_parent_str != mv.dest_parent_str {
                    refresh_dirs_pre.insert(mv.old_parent_str.clone());
                }
            }
            refresh_entries_pre = refresh_dirs_pre
                .into_iter()
                .map(|dir_str| {
                    let dk = hash_dedup_key("refresh", &dir_str);
                    (dir_str, dk)
                })
                .collect();
        } else if let Some(root_str) = bulk_refresh_root {
            let dk = hash_dedup_key("refresh_bulk_organize", root_str);
            refresh_entries_pre.push((root_str.to_string(), dk));
        }

        self.db
            .write_tx_retry(|tx| {
                let moves_for_tx = moves_for_tx.clone();
                let standalone_path = standalone_path.clone();
                let title_owned = title_owned.clone();
                let refresh_entries = refresh_entries_pre.clone();
                let file_hooks = self.file_hooks.clone();
                Box::pin(async move {
                    let mut hook_events = Vec::new();
                    if !refresh_entries.is_empty() {
                        let lock_keys: Vec<String> = refresh_entries
                            .iter()
                            .filter_map(|(_, dk)| {
                                OutboxDispatcher::dedup_lock_key(
                                    OUTBOX_TOPIC_MEDIA_SERVER_REFRESH,
                                    Some(dk.as_str()),
                                )
                            })
                            .collect();
                        let lock_refs: Vec<&str> = lock_keys.iter().map(String::as_str).collect();
                        acquire_tx_advisory_locks(tx, &lock_refs).await?;
                    }

                    // Canonical PG lock order: lock parent `version_targets` FOR UPDATE before
                    // mutating child `media_files` rows.
                    let target_row_locked = version_targets::Entity::find_by_id(target_id_i64)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?;

                    let renamed_len = moves_for_tx.len();
                    let mut staged_rows: Vec<(&PlannedOrganizeMove, media_files::Model)> =
                        Vec::with_capacity(renamed_len);

                    // Phase 1: move all affected rows to unique temporary placeholders so
                    // cyclic swaps (a <-> b) and chain renames (a -> b -> c) cannot trigger
                    // `uq_media_files_target_path` violations mid-batch.
                    for mv in &moves_for_tx {
                        let Some(file_row) = media_files::Entity::find_by_id(mv.media_file_id)
                            .one(tx)
                            .await?
                        else {
                            return Err(CoreError::NotFound(format!(
                                "Media file {} disappeared during organize",
                                mv.media_file_id
                            )));
                        };
                        if file_row.version_target_id != target_id_i64
                            || file_row.relative_path != mv.old_rel
                        {
                            return Err(CoreError::Conflict(format!(
                                "Media file {} changed concurrently during organize (expected target {} path '{}')",
                                mv.media_file_id, target_id_i64, mv.old_rel
                            )));
                        }
                        let mut active: media_files::ActiveModel = file_row.into();
                        active.relative_path = Set(format!(
                            ".marquee-org-tmp-{}-{}",
                            mv.media_file_id,
                            Uuid::new_v4().simple()
                        ));
                        let updated = active.update(tx).await?;
                        staged_rows.push((mv, updated));
                    }

                    // Phase 2: apply final destination relative paths, backfill `original_filename`
                    // when missing, and emit audit rows.
                    for (mv, file_row) in staged_rows {
                        let backfilled_orig = file_row
                            .original_filename
                            .clone()
                            .filter(|s| !s.trim().is_empty())
                            .or_else(|| {
                                Path::new(&mv.old_rel)
                                    .file_name()
                                    .and_then(|s| s.to_str())
                                    .map(|s| s.chars().take(512).collect())
                            });
                        let title = backfilled_orig
                            .clone()
                            .unwrap_or_else(|| mv.new_rel.clone());
                        let quality = file_row.quality_tier.clone();
                        let cf_score = file_row.custom_format_score;

                        let file_id_i64 = file_row.id;
                        let mut active: media_files::ActiveModel = file_row.into();
                        active.relative_path = Set(mv.new_rel.clone());
                        if backfilled_orig.is_some() {
                            active.original_filename = Set(backfilled_orig);
                        }
                        active.update(tx).await?;

                        let ep_ids =
                            crate::acquisition::history::episodes::load_media_file_episode_ids_tx(
                                tx, file_id_i64,
                            )
                            .await?;
                        let hist = activity_history::ActiveModel {
                            event_type: Set(ActivityEventType::Relocated.as_str().to_string()),
                            media_item_id: Set(Some(media_item_id)),
                            version_target_id: Set(Some(target_id_i64)),
                            episode_id: Set(ep_ids.first().copied()),
                            tracked_download_id: Set(None),
                            source_title: Set(title.chars().take(512).collect()),
                            quality: Set(quality),
                            custom_format_score: Set(cf_score),
                            protocol: Set(None),
                            indexer_name: Set(None),
                            download_client_name: Set(None),
                            details_json: Set(
                                json!({
                                    "from": mv.old_rel,
                                    "to": mv.new_rel,
                                })
                                .to_string(),
                            ),
                            created_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                        crate::acquisition::history::episodes::record_activity_history_episodes_tx(
                            tx, hist.id, &ep_ids,
                        )
                        .await?;
                        for hook in &file_hooks {
                            hook_events.extend(
                                hook.on_file_relocated_tx(
                                    tx,
                                    MediaFileId::new(file_id_i64),
                                    &mv.old_rel,
                                    &mv.new_rel,
                                )
                                .await?,
                            );
                        }
                    }

                    if enqueue_media_server_refresh || !refresh_entries.is_empty() {
                        for (dir_str, dk) in refresh_entries {
                            OutboxDispatcher::enqueue_in_tx_debounced_unlocked(
                                tx,
                                OutboxEventInput {
                                    topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                                    dedup_key: Some(dk),
                                    payload: json!({
                                        "event": "rename",
                                        "library_id": LibraryId::new(library_id),
                                        "media_item_id": MediaItemId::new(media_item_id),
                                        "version_target_id": VersionTargetId::new(target_id_i64),
                                        "path": dir_str,
                                    }),
                                },
                                MEDIA_SERVER_REFRESH_DEBOUNCE_SECS,
                            )
                            .await?;
                        }
                        if enqueue_media_server_refresh && renamed_len > 0 {
                            OutboxDispatcher::enqueue_in_tx(
                                tx,
                                OutboxEventInput {
                                    topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                                    dedup_key: Some(format!("rename:target:{target_id_i64}")),
                                    payload: json!({
                                        "event": "rename",
                                        "title": title_owned,
                                        "message": format!(
                                            "Renamed {renamed_len} file(s) for '{title_owned}'"
                                        ),
                                        "media_item_id": MediaItemId::new(media_item_id),
                                        "version_target_id": VersionTargetId::new(target_id_i64),
                                        "renamed": renamed_len,
                                    }),
                                },
                            )
                            .await?;
                        }
                    }
                    if let Some(ref new_folder_path) = standalone_path
                        && let Some(target_row) = target_row_locked
                        && target_row.folder_path != *new_folder_path
                    {
                        let mut active: version_targets::ActiveModel = target_row.into();
                        active.folder_path = Set(new_folder_path.clone());
                        active.updated_at = Set(now);
                        active.update(tx).await?;
                    }
                    Ok::<Vec<DomainEvent>, CoreError>(hook_events)
                })
            })
            .await
    }
}
