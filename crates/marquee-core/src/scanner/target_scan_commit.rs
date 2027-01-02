//! Transactional target scan commit and missing-folder pruning for `scanner::target_scan`.
//!
//! Owns `ScannerService::prune_missing_target_folder` and
//! `ScannerService::commit_target_scan_changes`. Does *not* own filesystem walking
//! (`scanner::discovery`), `ffprobe` execution (`scanner::target_scan`), or batched SQL helpers
//! (`scanner::persistence`).
//! Invariants: locks `version_targets FOR UPDATE` first (canonical PG lock order), filters
//! `episode_ids` against live `episodes` for `target_row.media_item_id` so concurrent catalog
//! refresh/rematch/merge cannot trigger `fk_mfe_episode` rollbacks, and publishes `MediaUpdated`
//! using the live `target_row.media_item_id`.

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use chrono::Utc;
use marquee_db::entities::{
    episodes, media_files, media_items, version_target_episodes, version_targets,
};
use marquee_db::rollups::recompute_target_rollups;
use marquee_db::{PgLockExt, acquire_tx_advisory_locks};
use marquee_domain::quality::{CompiledRuleset, QualityProfile};
use marquee_domain::{LibraryId, MediaItemId, VersionTargetId};
use sea_orm::sea_query::Expr;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QuerySelect, Set};
use serde_json::json;

use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::media_fs::{OUTBOX_TOPIC_MEDIA_SERVER_REFRESH, hash_dedup_key};
use crate::outbox::{MEDIA_SERVER_REFRESH_DEBOUNCE_SECS, OutboxDispatcher, OutboxEventInput};

use super::persistence::{
    PendingScanFile, prune_target_media_files_in_tx, upsert_target_media_files_in_tx,
};
use super::target_scan::TargetScanContext;
use super::types::TargetScanReport;
use super::{SCAN_DB_BATCH_CHUNK, ScannerService};

impl ScannerService {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn prune_missing_target_folder(
        &self,
        target_id: VersionTargetId,
        ctx: &TargetScanContext,
        unmonitor_deleted: bool,
        profile: &Option<QualityProfile>,
        ruleset: &Arc<CompiledRuleset>,
        refresh_media_servers: bool,
        refresh_dir_path: Option<String>,
        report: &mut TargetScanReport,
    ) -> Result<(), CoreError> {
        let pruned_ids: Vec<i64> = ctx.existing_files.iter().map(|e| e.id).collect();
        let mut unmonitor_ep_ids = BTreeSet::new();
        for existing in &ctx.existing_files {
            if let Some(ep_ids) = ctx.file_ep_map.get(&existing.id) {
                unmonitor_ep_ids.extend(ep_ids.iter().map(|e| e.as_i64()));
            }
        }
        report.files_pruned = pruned_ids.len();

        let now = Utc::now().fixed_offset();
        let media_item_type = ctx.media_item.media_type.clone();
        let profile_tx = profile.clone();
        let ruleset_tx = Arc::clone(ruleset);
        let refresh_dk = refresh_media_servers
            .then(|| {
                refresh_dir_path
                    .as_deref()
                    .map(|p| hash_dedup_key("ms_refresh:rescan", p))
            })
            .flatten();
        let (live_media_item_id, hook_events) = self
            .db
            .write_tx_retry(|tx| {
                let target_hooks = self.target_hooks.clone();
                let file_hooks = self.file_hooks.clone();
                let pruned_ids = pruned_ids.clone();
                let unmonitor_ep_ids = unmonitor_ep_ids.clone();
                let media_item_type = media_item_type.clone();
                let profile_tx = profile_tx.clone();
                let ruleset_tx = Arc::clone(&ruleset_tx);
                let refresh_dir_path = refresh_dir_path.clone();
                let refresh_dk = refresh_dk.clone();
                Box::pin(async move {
                    if let Some(ref dk) = refresh_dk
                        && let Some(lk) = OutboxDispatcher::dedup_lock_key(
                            OUTBOX_TOPIC_MEDIA_SERVER_REFRESH,
                            Some(dk.as_str()),
                        )
                    {
                        acquire_tx_advisory_locks(tx, &[lk.as_str()]).await?;
                    }
                    let Some(target_row) =
                        version_targets::Entity::find_by_id(target_id.as_i64())
                            .lock_exclusive_pg(tx)
                            .one(tx)
                            .await?
                    else {
                        return Ok::<_, CoreError>((None, Vec::new()));
                    };
                    let live_mid = target_row.media_item_id;
                    let target_library_id = target_row.library_id;

                    let mut hook_events = Vec::new();
                    for &pid in &pruned_ids {
                        for hook in &file_hooks {
                            hook_events.extend(
                                hook.before_file_deleted_tx(
                                    tx,
                                    marquee_domain::MediaFileId::new(pid),
                                )
                                .await?,
                            );
                        }
                    }
                    for chunk in pruned_ids.chunks(SCAN_DB_BATCH_CHUNK) {
                        media_files::Entity::delete_many()
                            .filter(media_files::Column::Id.is_in(chunk.to_vec()))
                            .exec(tx)
                            .await?;
                    }

                    if unmonitor_deleted {
                        if media_item_type == "movie" {
                            if target_row.monitored {
                                let mut active: version_targets::ActiveModel = target_row.into();
                                active.monitored = Set(false);
                                active.updated_at = Set(now);
                                active.update(tx).await?;
                            }
                        } else if !unmonitor_ep_ids.is_empty() {
                            let ep_vec: Vec<i64> = unmonitor_ep_ids.into_iter().collect();
                            for chunk in ep_vec.chunks(SCAN_DB_BATCH_CHUNK) {
                                version_target_episodes::Entity::update_many()
                                    .col_expr(
                                        version_target_episodes::Column::Monitored,
                                        Expr::value(false),
                                    )
                                    .filter(
                                        version_target_episodes::Column::VersionTargetId
                                            .eq(target_row.id),
                                    )
                                    .filter(
                                        version_target_episodes::Column::EpisodeId
                                            .is_in(chunk.to_vec()),
                                    )
                                    .exec(tx)
                                    .await?;
                            }
                        }
                    }

                    recompute_target_rollups(
                        tx,
                        target_id,
                        profile_tx.as_ref(),
                        Some(ruleset_tx.as_ref()),
                    )
                    .await?;
                    if refresh_media_servers
                        && !pruned_ids.is_empty()
                        && let Some(ref path_str) = refresh_dir_path
                    {
                        OutboxDispatcher::enqueue_in_tx_debounced_unlocked(
                            tx,
                            OutboxEventInput {
                                topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                                dedup_key: refresh_dk,
                                payload: json!({
                                    "event": "delete",
                                    "library_id": LibraryId::new(target_library_id),
                                    "media_item_id": MediaItemId::new(live_mid),
                                    "version_target_id": target_id,
                                    "path": path_str,
                                }),
                            },
                            MEDIA_SERVER_REFRESH_DEBOUNCE_SECS,
                        )
                        .await?;
                    }
                    for hook in &target_hooks {
                        hook_events.extend(hook.on_target_changed_tx(tx, target_id).await?);
                    }
                    Ok((Some(live_mid), hook_events))
                })
            })
            .await?;

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: MediaItemId::new(live_media_item_id.unwrap_or(ctx.media_item.id)),
            reason: "scan.target_pruned".to_string(),
        });
        for ev in hook_events {
            self.events.publish(ev);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn commit_target_scan_changes(
        &self,
        target_id: VersionTargetId,
        media_item: &media_items::Model,
        pending_upserts: Vec<PendingScanFile>,
        pruned_ids: Vec<i64>,
        pruned_ep_ids: BTreeSet<i64>,
        unmonitor_deleted: bool,
        profile: &Option<QualityProfile>,
        ruleset: &Arc<CompiledRuleset>,
        updated_target_folder_path: Option<String>,
        refresh_media_servers: bool,
        refresh_dir_path: Option<String>,
    ) -> Result<Vec<i64>, CoreError> {
        let now = Utc::now().fixed_offset();
        let media_item_type = media_item.media_type.clone();
        let profile_tx = profile.clone();
        let ruleset_tx = Arc::clone(ruleset);
        let any_stem_swap = pending_upserts
            .iter()
            .any(|p| p.replace_existing_id.is_some());
        let refresh_dk = refresh_media_servers
            .then(|| {
                refresh_dir_path
                    .as_deref()
                    .map(|p| hash_dedup_key("ms_refresh:rescan", p))
            })
            .flatten();

        let (live_media_item_id, touched_file_ids, hook_events) = self
            .db
            .write_tx_retry(|tx| {
                let target_hooks = self.target_hooks.clone();
                let file_hooks = self.file_hooks.clone();
                let pending_upserts = pending_upserts.clone();
                let pruned_ids = pruned_ids.clone();
                let pruned_ep_ids = pruned_ep_ids.clone();
                let media_item_type = media_item_type.clone();
                let profile_tx = profile_tx.clone();
                let ruleset_tx = Arc::clone(&ruleset_tx);
                let updated_target_folder_path = updated_target_folder_path.clone();
                let refresh_dir_path = refresh_dir_path.clone();
                let refresh_dk = refresh_dk.clone();
                Box::pin(async move {
                    if let Some(ref dk) = refresh_dk
                        && let Some(lk) = OutboxDispatcher::dedup_lock_key(
                            OUTBOX_TOPIC_MEDIA_SERVER_REFRESH,
                            Some(dk.as_str()),
                        )
                    {
                        acquire_tx_advisory_locks(tx, &[lk.as_str()]).await?;
                    }
                    let Some(target_row) =
                        version_targets::Entity::find_by_id(target_id.as_i64())
                            .lock_exclusive_pg(tx)
                            .one(tx)
                            .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Version target {} not found",
                            target_id.as_i64()
                        )));
                    };
                    let live_mid = target_row.media_item_id;
                    let target_row = if let Some(ref new_folder) = updated_target_folder_path
                        && &target_row.folder_path != new_folder
                    {
                        let mut active: version_targets::ActiveModel = target_row.into();
                        active.folder_path = Set(new_folder.clone());
                        active.updated_at = Set(now);
                        active.update(tx).await?
                    } else {
                        target_row
                    };

                    // Reconcile pending `episode_ids` against currently existing episodes for the
                    // live `media_item_id` so concurrent catalog refresh/rematch/merge during
                    // `ffprobe` cannot trigger a non-retryable `fk_mfe_episode` violation.
                    let mut filtered_upserts = pending_upserts;
                    let referenced_ep_ids: Vec<i64> = filtered_upserts
                        .iter()
                        .flat_map(|p| p.episode_ids.iter().copied())
                        .collect::<HashSet<_>>()
                        .into_iter()
                        .collect();
                    if !referenced_ep_ids.is_empty() {
                        let mut live_ep_ids: HashSet<i64> = HashSet::new();
                        for chunk in referenced_ep_ids.chunks(SCAN_DB_BATCH_CHUNK) {
                            let rows: Vec<i64> = episodes::Entity::find()
                                .select_only()
                                .column(episodes::Column::Id)
                                .filter(episodes::Column::MediaItemId.eq(live_mid))
                                .filter(episodes::Column::Id.is_in(chunk.to_vec()))
                                .into_tuple()
                                .all(tx)
                                .await?;
                            live_ep_ids.extend(rows);
                        }
                        for p in &mut filtered_upserts {
                            p.episode_ids.retain(|eid| live_ep_ids.contains(eid));
                        }
                    }

                    let mut hook_events = Vec::new();
                    let mut touched_file_ids = Vec::new();
                    if !filtered_upserts.is_empty() {
                        touched_file_ids = upsert_target_media_files_in_tx(
                            tx,
                            target_row.id,
                            filtered_upserts,
                            now,
                        )
                        .await?;
                        for &fid in &touched_file_ids {
                            for hook in &file_hooks {
                                hook_events.extend(
                                    hook.on_file_discovered_tx(
                                        tx,
                                        target_id,
                                        marquee_domain::MediaFileId::new(fid),
                                    )
                                    .await?,
                                );
                            }
                        }
                    }

                    if !pruned_ids.is_empty() {
                        hook_events.extend(
                            prune_target_media_files_in_tx(
                                tx,
                                &target_row,
                                &media_item_type,
                                pruned_ids.clone(),
                                pruned_ep_ids,
                                unmonitor_deleted,
                                now,
                                &file_hooks,
                            )
                            .await?,
                        );
                    }

                    recompute_target_rollups(
                        tx,
                        target_id,
                        profile_tx.as_ref(),
                        Some(ruleset_tx.as_ref()),
                    )
                    .await?;
                    if refresh_media_servers
                        && (!touched_file_ids.is_empty() || !pruned_ids.is_empty())
                        && let Some(ref path_str) = refresh_dir_path
                    {
                        OutboxDispatcher::enqueue_in_tx_debounced_unlocked(
                            tx,
                            OutboxEventInput {
                                topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                                dedup_key: refresh_dk,
                                payload: json!({
                                    "event": if any_stem_swap { "rename" } else { "upgrade" },
                                    "library_id": LibraryId::new(target_row.library_id),
                                    "media_item_id": MediaItemId::new(live_mid),
                                    "version_target_id": target_id,
                                    "path": path_str,
                                }),
                            },
                            MEDIA_SERVER_REFRESH_DEBOUNCE_SECS,
                        )
                        .await?;
                    }
                    for hook in &target_hooks {
                        hook_events.extend(hook.on_target_changed_tx(tx, target_id).await?);
                    }
                    Ok::<_, CoreError>((live_mid, touched_file_ids, hook_events))
                })
            })
            .await?;

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: MediaItemId::new(live_media_item_id),
            reason: "scan.target_updated".to_string(),
        });
        for ev in hook_events {
            self.events.publish(ev);
        }
        for &fid in &touched_file_ids {
            for hook in &self.file_hooks {
                hook.after_file_discovered(target_id, marquee_domain::MediaFileId::new(fid))
                    .await;
            }
        }
        Ok(touched_file_ids)
    }
}
