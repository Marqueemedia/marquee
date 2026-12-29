//! Media item and version target deletion with optional disk/recycle-bin cleanup.
//!
//! Owns `delete_media_item`, `delete_target`, optional import-exclusion recording, and disk
//! deletion planning. Does *not* own target updates (`targets::crud`) or file moves (`targets::relocation`).
//! Invariants: disk I/O runs strictly outside DB write transactions under per-target locks and
//! honors `read_only_mode`; publishes `DomainEvent::MediaUpdated` and `DomainEvent::RequestUpdated`
//! for any affected requests after commit.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use chrono::Utc;
use marquee_db::entities::{media_files, media_items, root_folders, version_targets};
use marquee_db::{PgLockExt, acquire_tx_advisory_locks};
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::{LibraryId, MediaItemId, VersionTargetId};
use sea_orm::{
    ColumnTrait, DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect,
};
use serde_json::json;

use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::media_fs::{
    OUTBOX_TOPIC_MEDIA_SERVER_REFRESH, OUTBOX_TOPIC_NOTIFICATION_DISPATCH, ensure_within_root,
    hash_dedup_key, load_media_management_config, move_to_recycle_bin, prune_empty_dirs_up_to,
    resolve_target_base_dir_async,
};
use crate::outbox::{MEDIA_SERVER_REFRESH_DEBOUNCE_SECS, OutboxDispatcher, OutboxEventInput};

use super::TargetService;
use super::exclusions::{exclusion_lock_keys_for_item_tx, record_import_exclusion_unlocked_tx};

const SQL_IN_CHUNK_SIZE: usize = 500;

pub(super) struct DiskFileDeletion {
    pub(super) root_path: PathBuf,
    pub(super) target_dir: PathBuf,
    pub(super) file_path: PathBuf,
}

impl TargetService {
    /// Deletes a `media_items` row and all of its `version_targets`, optionally removing files
    /// from disk (honoring `read_only_mode` and recycle bin) and recording an import exclusion.
    ///
    /// Side effects: enqueues media-server refresh + delete notification outbox events in-TX,
    /// and publishes `DomainEvent::MediaUpdated` + `DomainEvent::RequestUpdated` post-commit.
    pub async fn delete_media_item(
        &self,
        id: MediaItemId,
        delete_files: bool,
        add_import_exclusion: bool,
    ) -> Result<(), CoreError> {
        let now = Utc::now().fixed_offset();
        let target_ids_to_lock: Vec<VersionTargetId> = version_targets::Entity::find()
            .select_only()
            .column(version_targets::Column::Id)
            .filter(version_targets::Column::MediaItemId.eq(id.as_i64()))
            .into_tuple::<i64>()
            .all(self.db.read().conn())
            .await?
            .into_iter()
            .map(VersionTargetId::new)
            .collect();
        let _target_locks = self.target_locks.lock_targets(target_ids_to_lock).await;

        // Precompute refresh paths outside write_tx before deleting files on disk so standalone
        // file detection never hits NotFound or runs blocking canonicalize inside write_tx.
        let precomputed_refresh_paths: HashMap<i64, String> = {
            let conn = self.db.read().conn();
            let t_rows = version_targets::Entity::find()
                .filter(version_targets::Column::MediaItemId.eq(id.as_i64()))
                .all(conn)
                .await?;
            let rf_ids: Vec<i64> = t_rows
                .iter()
                .map(|t| t.root_folder_id)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let mut rf_map: HashMap<i64, String> = HashMap::with_capacity(rf_ids.len());
            for chunk in rf_ids.chunks(SQL_IN_CHUNK_SIZE) {
                for rf in root_folders::Entity::find()
                    .filter(root_folders::Column::Id.is_in(chunk.to_vec()))
                    .all(conn)
                    .await?
                {
                    rf_map.insert(rf.id, rf.path);
                }
            }
            let mut paths = HashMap::new();
            for t in &t_rows {
                if let Some(root_str) = rf_map.get(&t.root_folder_id)
                    && let Ok((target_dir, _)) = resolve_target_base_dir_async(
                        PathBuf::from(root_str),
                        t.folder_path.clone(),
                    )
                    .await
                {
                    paths.insert(t.id, target_dir.to_string_lossy().to_string());
                }
            }
            paths
        };

        let disk_plan = if delete_files {
            let mm_cfg = load_media_management_config(&self.config_store).await?;
            if mm_cfg.read_only_mode {
                return Err(CoreError::Forbidden(
                    "Read-Only Safe Mode is enabled; deleting media files from disk is blocked"
                        .to_string(),
                ));
            }
            let deletions = self.collect_disk_deletions_for_media(id).await?;
            Some((mm_cfg, deletions))
        } else {
            None
        };

        if let Some((mm_cfg, deletions)) = disk_plan {
            delete_disk_files(&mm_cfg, deletions).await?;
        }

        let hook_events = self
            .db
            .write_tx_retry(|tx| {
                let target_hooks = self.target_hooks.clone();
                let precomputed_refresh_paths = precomputed_refresh_paths.clone();
                Box::pin(async move {
                    let Some(item) = media_items::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Media item {} not found",
                            id.as_i64()
                        )));
                    };

                    // Acquire all advisory locks (exclusions + outbox refresh dedup keys) ONCE
                    // upfront BEFORE locking `version_targets` or invoking sidecar delete hooks.
                    let (excl_plan, mut advisory_keys) = if add_import_exclusion {
                        let (plan, keys) = exclusion_lock_keys_for_item_tx(tx, &item, false).await?;
                        (Some(plan), keys)
                    } else {
                        (None, Vec::new())
                    };
                    let season_ids: Vec<i64> = marquee_db::entities::seasons::Entity::find()
                        .select_only()
                        .column(marquee_db::entities::seasons::Column::Id)
                        .filter(marquee_db::entities::seasons::Column::MediaItemId.eq(item.id))
                        .into_tuple::<i64>()
                        .all(tx)
                        .await?;
                    advisory_keys.push(format!("catalog:media:{}", item.id));
                    advisory_keys.push(crate::artwork::media_artwork_lock_key(item.id));
                    for sid in season_ids {
                        advisory_keys.push(crate::artwork::season_artwork_lock_key(sid));
                    }
                    for path_str in precomputed_refresh_paths.values() {
                        let dk = hash_dedup_key("ms_refresh:delete", path_str);
                        if let Some(lk) = OutboxDispatcher::dedup_lock_key(
                            OUTBOX_TOPIC_MEDIA_SERVER_REFRESH,
                            Some(dk.as_str()),
                        ) {
                            advisory_keys.push(lk);
                        }
                    }
                    let advisory_refs: Vec<&str> =
                        advisory_keys.iter().map(String::as_str).collect();
                    acquire_tx_advisory_locks(tx, &advisory_refs).await?;

                    // Re-read `media_items` under `catalog:media:{id}` so concurrent merge/delete
                    // returns 404 NotFound without writing stale exclusions or notifications.
                    let Some(item) = media_items::Entity::find_by_id(id.as_i64()).one(tx).await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Media item {} not found",
                            id.as_i64()
                        )));
                    };
                    let excl_lock = match excl_plan {
                        Some(plan) => {
                            Some(plan.verify_into_witness_tx(tx, &item, &advisory_keys).await?)
                        }
                        None => None,
                    };

                    // Canonical PG lock order: lock `version_targets` ORDER BY id ASC FOR UPDATE
                    // before sidecar `before_media_deleted_tx` hooks touch `media_requests`.
                    let targets = version_targets::Entity::find()
                        .filter(version_targets::Column::MediaItemId.eq(item.id))
                        .order_by_asc(version_targets::Column::Id)
                        .lock_exclusive_pg(tx)
                        .all(tx)
                        .await?;

                    let mut hook_events = Vec::new();
                    for hook in &target_hooks {
                        hook_events
                            .extend(hook.before_media_deleted_tx(tx, MediaItemId::new(item.id)).await?);
                    }

                    // Snapshot tag_ids before cascade delete so tag-filtered media servers still
                    // receive delete refreshes asynchronously via OutboxDispatcher.
                    let mut target_tags_map: HashMap<i64, Vec<i64>> = HashMap::new();
                    let t_ids: Vec<i64> = targets.iter().map(|t| t.id).collect();
                    for chunk in t_ids.chunks(SQL_IN_CHUNK_SIZE) {
                        for link in marquee_db::entities::version_target_tags::Entity::find()
                            .filter(
                                marquee_db::entities::version_target_tags::Column::VersionTargetId
                                    .is_in(chunk.to_vec()),
                            )
                            .all(tx)
                            .await?
                        {
                            target_tags_map
                                .entry(link.version_target_id)
                                .or_default()
                                .push(link.tag_id);
                        }
                    }

                    if let Some(ref lock) = excl_lock {
                        record_import_exclusion_unlocked_tx(tx, &item, lock, now).await?;
                    }

                    let del_res = media_items::Entity::delete_by_id(item.id).exec(tx).await?;
                    if del_res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!(
                            "Media item {} not found",
                            item.id
                        )));
                    }

                    let all_tag_ids: Vec<i64> = target_tags_map
                        .values()
                        .flatten()
                        .copied()
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect();

                    for t in &targets {
                        if let Some(path_str) = precomputed_refresh_paths.get(&t.id) {
                            let tag_ids = target_tags_map.remove(&t.id).unwrap_or_default();
                            OutboxDispatcher::enqueue_in_tx_debounced_unlocked(
                                tx,
                                OutboxEventInput {
                                    topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                                    dedup_key: Some(hash_dedup_key("ms_refresh:delete", path_str)),
                                    payload: json!({
                                        "event": "delete",
                                        "library_id": LibraryId::new(t.library_id),
                                        "media_item_id": MediaItemId::new(item.id),
                                        "version_target_id": VersionTargetId::new(t.id),
                                        "path": path_str,
                                        "tag_ids": tag_ids,
                                    }),
                                },
                                MEDIA_SERVER_REFRESH_DEBOUNCE_SECS,
                            )
                            .await?;
                        }
                    }

                    OutboxDispatcher::enqueue_in_tx(
                        tx,
                        OutboxEventInput {
                            topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                            dedup_key: None,
                            payload: json!({
                                "event": "delete",
                                "title": item.title,
                                "message": format!("Deleted '{}' from library", item.title),
                                "media_item_id": MediaItemId::new(item.id),
                                "delete_files": delete_files,
                                "tag_ids": all_tag_ids,
                            }),
                        },
                    )
                    .await?;

                    Ok::<_, CoreError>(hook_events)
                })
            })
            .await?;

        if let Some(ref art) = self.artwork {
            art.remove_media_dir(id.as_i64()).await;
        }
        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: id,
            reason: "media.deleted".to_string(),
        });
        publish_deduped_hook_events(&self.events, hook_events);
        Ok(())
    }

    /// Deletes a single `version_targets` row (and its parent `media_items` row when no sibling
    /// targets remain), optionally deleting files on disk and recording an import exclusion.
    ///
    /// Side effects: enqueues media-server refresh + notification outbox events in-TX and
    /// publishes `DomainEvent::MediaUpdated` + `DomainEvent::RequestUpdated` post-commit.
    pub async fn delete_target(
        &self,
        id: VersionTargetId,
        delete_files: bool,
        add_import_exclusion: bool,
    ) -> Result<(), CoreError> {
        let now = Utc::now().fixed_offset();
        let _target_lock = self.target_locks.lock_target(id).await;

        // Precompute refresh path outside write_tx before deleting files on disk.
        let precomputed_refresh_path: Option<String> = {
            let conn = self.db.read().conn();
            if let Some(t) = version_targets::Entity::find_by_id(id.as_i64())
                .one(conn)
                .await?
                && let Some(rf) = root_folders::Entity::find_by_id(t.root_folder_id)
                    .one(conn)
                    .await?
            {
                resolve_target_base_dir_async(PathBuf::from(&rf.path), t.folder_path.clone())
                    .await
                    .ok()
                    .map(|(dir, _)| dir.to_string_lossy().to_string())
            } else {
                None
            }
        };

        let disk_plan = if delete_files {
            let mm_cfg = load_media_management_config(&self.config_store).await?;
            if mm_cfg.read_only_mode {
                return Err(CoreError::Forbidden(
                    "Read-Only Safe Mode is enabled; deleting media files from disk is blocked"
                        .to_string(),
                ));
            }
            let deletions = self.collect_disk_deletions_for_target(id).await?;
            Some((mm_cfg, deletions))
        } else {
            None
        };

        if let Some((mm_cfg, deletions)) = disk_plan {
            delete_disk_files(&mm_cfg, deletions).await?;
        }

        let (media_item_id, media_deleted, hook_events) = self
            .db
            .write_tx_retry(|tx| {
                let target_hooks = self.target_hooks.clone();
                let refresh_path = precomputed_refresh_path.clone();
                Box::pin(async move {
                    let Some(target_peek) = version_targets::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Version target {} not found",
                            id.as_i64()
                        )));
                    };
                    let item_opt = media_items::Entity::find_by_id(target_peek.media_item_id)
                        .one(tx)
                        .await?;

                    // Acquire all advisory locks (exclusions + outbox refresh dedup key) ONCE
                    // upfront BEFORE locking `version_targets` FOR UPDATE or calling delete hooks.
                    let (excl_plan, mut advisory_keys) = if add_import_exclusion
                        && let Some(ref item) = item_opt
                    {
                        let (plan, keys) = exclusion_lock_keys_for_item_tx(tx, item, false).await?;
                        (Some(plan), keys)
                    } else {
                        (None, Vec::new())
                    };
                    let season_ids: Vec<i64> = marquee_db::entities::seasons::Entity::find()
                        .select_only()
                        .column(marquee_db::entities::seasons::Column::Id)
                        .filter(
                            marquee_db::entities::seasons::Column::MediaItemId
                                .eq(target_peek.media_item_id),
                        )
                        .into_tuple::<i64>()
                        .all(tx)
                        .await?;
                    advisory_keys.push(format!("catalog:media:{}", target_peek.media_item_id));
                    advisory_keys.push(crate::artwork::media_artwork_lock_key(
                        target_peek.media_item_id,
                    ));
                    for sid in season_ids {
                        advisory_keys.push(crate::artwork::season_artwork_lock_key(sid));
                    }
                    if let Some(ref path_str) = refresh_path {
                        let dk = hash_dedup_key("ms_refresh:delete", path_str);
                        if let Some(lk) = OutboxDispatcher::dedup_lock_key(
                            OUTBOX_TOPIC_MEDIA_SERVER_REFRESH,
                            Some(dk.as_str()),
                        ) {
                            advisory_keys.push(lk);
                        }
                    }
                    let advisory_refs: Vec<&str> =
                        advisory_keys.iter().map(String::as_str).collect();
                    acquire_tx_advisory_locks(tx, &advisory_refs).await?;

                    let Some(target) = version_targets::Entity::find_by_id(id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Version target {} not found",
                            id.as_i64()
                        )));
                    };
                    if target.media_item_id != target_peek.media_item_id {
                        return Err(CoreError::Conflict(
                            "Version target was merged or reassigned concurrently".to_string(),
                        ));
                    }
                    let item_opt = media_items::Entity::find_by_id(target.media_item_id)
                        .one(tx)
                        .await?;
                    let excl_lock = match (excl_plan, item_opt.as_ref()) {
                        (Some(plan), Some(live_item)) => Some(
                            plan.verify_into_witness_tx(tx, live_item, &advisory_keys)
                                .await?,
                        ),
                        _ => None,
                    };
                    let item_id = target.media_item_id;
                    let target_library_id = target.library_id;
                    let target_label = target.label.clone();
                    let tag_ids: Vec<i64> = marquee_db::entities::version_target_tags::Entity::find()
                        .select_only()
                        .column(marquee_db::entities::version_target_tags::Column::TagId)
                        .filter(
                            marquee_db::entities::version_target_tags::Column::VersionTargetId
                                .eq(id.as_i64()),
                        )
                        .into_tuple()
                        .all(tx)
                        .await?;
                    let item_title = item_opt
                        .as_ref()
                        .map(|m| m.title.clone())
                        .unwrap_or_else(|| format!("Media #{item_id}"));

                    let mut hook_events = Vec::new();
                    for hook in &target_hooks {
                        hook_events.extend(hook.before_target_deleted_tx(tx, id).await?);
                    }

                    if let (Some(lock), Some(item)) = (&excl_lock, &item_opt) {
                        record_import_exclusion_unlocked_tx(tx, item, lock, now).await?;
                    }

                    version_targets::Entity::delete_by_id(id.as_i64())
                        .exec(tx)
                        .await?;

                    let remaining = version_targets::Entity::find()
                        .filter(version_targets::Column::MediaItemId.eq(item_id))
                        .count(tx)
                        .await?;
                    let media_deleted = remaining == 0;
                    if media_deleted {
                        for hook in &target_hooks {
                            hook_events.extend(
                                hook.before_media_deleted_tx(tx, MediaItemId::new(item_id))
                                    .await?,
                            );
                        }
                        media_items::Entity::delete_by_id(item_id).exec(tx).await?;
                    }

                    if let Some(ref path_str) = refresh_path {
                        OutboxDispatcher::enqueue_in_tx_debounced_unlocked(
                            tx,
                            OutboxEventInput {
                                topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                                dedup_key: Some(hash_dedup_key("ms_refresh:delete", path_str)),
                                payload: json!({
                                    "event": "delete",
                                    "library_id": LibraryId::new(target_library_id),
                                    "media_item_id": MediaItemId::new(item_id),
                                    "version_target_id": id,
                                    "path": path_str,
                                    "tag_ids": tag_ids,
                                }),
                            },
                            MEDIA_SERVER_REFRESH_DEBOUNCE_SECS,
                        )
                        .await?;
                    }
                    OutboxDispatcher::enqueue_in_tx(
                        tx,
                        OutboxEventInput {
                            topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                            dedup_key: None,
                            payload: json!({
                                "event": "delete",
                                "title": item_title,
                                "message": format!(
                                    "Deleted '{}' ({}) from library",
                                    item_title, target_label
                                ),
                                "media_item_id": MediaItemId::new(item_id),
                                "version_target_id": id,
                                "delete_files": delete_files,
                                "tag_ids": tag_ids,
                            }),
                        },
                    )
                    .await?;

                    Ok::<_, CoreError>((MediaItemId::new(item_id), media_deleted, hook_events))
                })
            })
            .await?;

        if media_deleted
            && let Some(ref art) = self.artwork
        {
            art.remove_media_dir(media_item_id.as_i64()).await;
        }
        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id,
            reason: "target.deleted".to_string(),
        });
        publish_deduped_hook_events(&self.events, hook_events);
        Ok(())
    }

    async fn collect_disk_deletions_for_media(
        &self,
        media_item_id: MediaItemId,
    ) -> Result<Vec<DiskFileDeletion>, CoreError> {
        let conn = self.db.read().conn();
        if media_items::Entity::find_by_id(media_item_id.as_i64())
            .one(conn)
            .await?
            .is_none()
        {
            return Err(CoreError::NotFound(format!(
                "Media item {} not found",
                media_item_id.as_i64()
            )));
        }
        let targets = version_targets::Entity::find()
            .filter(version_targets::Column::MediaItemId.eq(media_item_id.as_i64()))
            .all(conn)
            .await?;
        collect_disk_deletions_for_targets(conn, &targets).await
    }

    async fn collect_disk_deletions_for_target(
        &self,
        target_id: VersionTargetId,
    ) -> Result<Vec<DiskFileDeletion>, CoreError> {
        let conn = self.db.read().conn();
        let Some(target) = version_targets::Entity::find_by_id(target_id.as_i64())
            .one(conn)
            .await?
        else {
            return Err(CoreError::NotFound(format!(
                "Version target {} not found",
                target_id.as_i64()
            )));
        };
        collect_disk_deletions_for_targets(conn, &[target]).await
    }
}

async fn collect_disk_deletions_for_targets(
    conn: &DatabaseConnection,
    targets: &[version_targets::Model],
) -> Result<Vec<DiskFileDeletion>, CoreError> {
    if targets.is_empty() {
        return Ok(Vec::new());
    }
    let rf_ids: Vec<i64> = targets
        .iter()
        .map(|t| t.root_folder_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut rf_map: HashMap<i64, String> = HashMap::with_capacity(rf_ids.len());
    for chunk in rf_ids.chunks(SQL_IN_CHUNK_SIZE) {
        for r in root_folders::Entity::find()
            .filter(root_folders::Column::Id.is_in(chunk.to_vec()))
            .all(conn)
            .await?
        {
            rf_map.insert(r.id, r.path);
        }
    }

    let target_ids: Vec<i64> = targets.iter().map(|t| t.id).collect();
    let mut files = Vec::new();
    for chunk in target_ids.chunks(SQL_IN_CHUNK_SIZE) {
        let mut batch = media_files::Entity::find()
            .filter(media_files::Column::VersionTargetId.is_in(chunk.to_vec()))
            .all(conn)
            .await?;
        files.append(&mut batch);
    }

    let mut files_by_target: HashMap<i64, Vec<String>> = HashMap::new();
    for f in files {
        files_by_target
            .entry(f.version_target_id)
            .or_default()
            .push(f.relative_path);
    }

    let mut out = Vec::new();
    for t in targets {
        let Some(root_str) = rf_map.get(&t.root_folder_id) else {
            continue;
        };
        let root_path = PathBuf::from(root_str);
        if !tokio::fs::try_exists(&root_path).await.unwrap_or(false) {
            continue;
        }
        let (target_dir, _) =
            resolve_target_base_dir_async(root_path.clone(), t.folder_path.clone()).await?;
        for rel in files_by_target.remove(&t.id).unwrap_or_default() {
            let file_path = target_dir.join(&rel);
            out.push(DiskFileDeletion {
                root_path: root_path.clone(),
                target_dir: target_dir.clone(),
                file_path,
            });
        }
    }
    Ok(out)
}

pub(super) async fn delete_disk_files(
    mm_cfg: &MediaManagementConfig,
    deletions: Vec<DiskFileDeletion>,
) -> Result<(), CoreError> {
    if deletions.is_empty() {
        return Ok(());
    }
    if mm_cfg.read_only_mode {
        return Err(CoreError::validation(
            "Cannot delete media files while Read-Only Safe Mode is enabled",
            Some("delete_files"),
        ));
    }

    let recycle_bin = mm_cfg
        .recycle_bin_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let prune_empty = mm_cfg.delete_empty_folders;

    tokio::task::spawn_blocking(move || {
        for d in deletions {
            let meta = match std::fs::symlink_metadata(&d.file_path) {
                Ok(m) => m,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => {
                    return Err(CoreError::Internal(anyhow::anyhow!(
                        "Failed to inspect '{}' before delete: {err}",
                        d.file_path.display()
                    )));
                }
            };
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(CoreError::validation(
                    format!(
                        "Refusing to delete non-regular or symlink path '{}'",
                        d.file_path.display()
                    ),
                    Some("delete_files"),
                ));
            }
            let safe_path = ensure_within_root(&d.root_path, &d.file_path)?;
            if let Some(ref rb) = recycle_bin {
                move_to_recycle_bin(&safe_path, &d.root_path, Path::new(rb))?;
            } else if let Err(err) = std::fs::remove_file(&safe_path)
                && err.kind() != std::io::ErrorKind::NotFound
            {
                return Err(CoreError::Internal(anyhow::anyhow!(
                    "Failed to delete '{}': {err}",
                    safe_path.display()
                )));
            }
            if prune_empty {
                if let Some(parent) = safe_path.parent() {
                    prune_empty_dirs_up_to(parent, &d.root_path);
                }
                prune_empty_dirs_up_to(&d.target_dir, &d.root_path);
            }
        }
        Ok::<_, CoreError>(())
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("Disk deletion task failed: {e}")))?
}

fn publish_deduped_hook_events(events: &crate::events::EventBus, hook_events: Vec<DomainEvent>) {
    let mut seen_request_ids = BTreeSet::new();
    for ev in hook_events {
        if let DomainEvent::RequestUpdated { request_id, .. } = &ev
            && !seen_request_ids.insert(request_id.as_i64())
        {
            continue;
        }
        events.publish(ev);
    }
}
