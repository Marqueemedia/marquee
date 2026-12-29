//! Transactional DB commit and post-commit domain event publishing for single-file imports.
//!
//! Owns `ImportCommitInput`, `ImportService::commit_import_tx`, `apply_metadata_to_media_file`,
//! and `ImportService::publish_import_events`. Does *not* own blocking disk transfers
//! (`importer::transfer`) or source validation (`import_flow::validation`).
//! Invariants: runs `media_files`, `media_file_episodes`, relocation updates, rollup recompute,
//! `activity_history`, outbox events, and `TargetLifecycleHook`s in one `write_tx_retry`, locking
//! `version_targets` upfront in canonical ascending ID order (`lock_exclusive_pg`).

use std::sync::Arc;

use chrono::Utc;
use marquee_db::entities::{
    activity_history, libraries, media_file_episodes, media_files, tracked_downloads,
    version_targets,
};
use sea_orm::PaginatorTrait;
use marquee_db::{PgLockExt, acquire_tx_advisory_locks};
use marquee_db::rollups::recompute_target_rollups;
use marquee_domain::quality::{CompiledRuleset, QualityProfile};
use marquee_domain::{
    ActivityEventType, ActivityHistoryId, LibraryId, MediaItemId, TrackedDownloadId,
    VersionTargetId,
};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use serde_json::json;

use super::super::ImportService;
use super::super::naming::clean_opt_len;
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::media_fs::{
    ExtractedFileMetadata, OUTBOX_TOPIC_MEDIA_SERVER_REFRESH, OUTBOX_TOPIC_NOTIFICATION_DISPATCH,
    TransferOutcome, hash_dedup_key,
};
use crate::outbox::{OutboxDispatcher, OutboxEventInput};

#[derive(Clone)]
pub(super) struct ImportCommitInput {
    pub(super) target_id: i64,
    pub(super) media_item_id: i64,
    pub(super) old_library_id: i64,
    pub(super) library_id: i64,
    pub(super) item_title: String,
    pub(super) final_rel_path: String,
    pub(super) size_bytes: i64,
    pub(super) ep_ids_raw: Vec<i64>,
    pub(super) primary_episode_id: Option<i64>,
    pub(super) superseded_ids: Vec<i64>,
    pub(super) replace_existing: bool,
    pub(super) replaced_rel_paths: Vec<String>,
    pub(super) extra_rel_paths: Vec<String>,
    pub(super) meta: ExtractedFileMetadata,
    pub(super) edition_clean: Option<String>,
    pub(super) orig_name_clean: Option<String>,
    pub(super) source_path: String,
    pub(super) req_source_title: String,
    pub(super) protocol_str: Option<String>,
    pub(super) indexer_name: Option<String>,
    pub(super) client_name: Option<String>,
    pub(super) tracked_download_id: Option<i64>,
    pub(super) updated_standalone_folder_path: Option<String>,
    pub(super) reloc_tx_info: Option<(i64, i64, String, String, i64, Option<i64>)>,
    pub(super) old_refresh_path_str: Option<String>,
    pub(super) dest_parent_str: String,
    pub(super) refresh_dedup_key: String,
    pub(super) is_upgrade: bool,
    pub(super) outcome: TransferOutcome,
    pub(super) copy_fallback_warning: bool,
    pub(super) profile: Option<QualityProfile>,
    pub(super) ruleset: Arc<CompiledRuleset>,
}

impl ImportService {
    pub(super) async fn commit_import_tx(
        &self,
        input: ImportCommitInput,
    ) -> Result<(media_files::Model, ActivityHistoryId, Vec<DomainEvent>), CoreError> {
        let now = Utc::now().fixed_offset();
        let target_hooks = self.target_hooks.clone();
        let file_hooks = self.file_hooks.clone();
        self.db
            .write_tx_retry(|tx| {
                let input = input.clone();
                let target_hooks = target_hooks.clone();
                let file_hooks = file_hooks.clone();
                Box::pin(async move {
                    // Canonical PG lock order: single upfront outbox dedup advisory lock batch ->
                    // libraries (sorted FOR SHARE) -> version_targets (sorted FOR UPDATE).
                    let old_refresh_dk = input
                        .old_refresh_path_str
                        .as_deref()
                        .map(|p| hash_dedup_key("ms_refresh:delete", p));
                    let mut advisory_keys = Vec::new();
                    if let Some(ref dk) = old_refresh_dk
                        && let Some(lk) = OutboxDispatcher::dedup_lock_key(
                            OUTBOX_TOPIC_MEDIA_SERVER_REFRESH,
                            Some(dk.as_str()),
                        )
                    {
                        advisory_keys.push(lk);
                    }
                    if let Some(lk) = OutboxDispatcher::dedup_lock_key(
                        OUTBOX_TOPIC_MEDIA_SERVER_REFRESH,
                        Some(input.refresh_dedup_key.as_str()),
                    ) {
                        advisory_keys.push(lk);
                    }
                    let advisory_refs: Vec<&str> =
                        advisory_keys.iter().map(String::as_str).collect();
                    acquire_tx_advisory_locks(tx, &advisory_refs).await?;

                    let mut lock_lib_ids = vec![input.old_library_id, input.library_id];
                    if let Some((new_lib_id, _, _, _, _, _)) = input.reloc_tx_info {
                        lock_lib_ids.push(new_lib_id);
                    }
                    lock_lib_ids.sort_unstable();
                    lock_lib_ids.dedup();
                    let _ = libraries::Entity::find()
                        .filter(libraries::Column::Id.is_in(lock_lib_ids))
                        .order_by_asc(libraries::Column::Id)
                        .lock_shared_pg(tx)
                        .all(tx)
                        .await?;

                    let mut lock_target_ids = vec![input.target_id];
                    if let Some((_, _, _, _, _, Some(rep_id))) = input.reloc_tx_info {
                        lock_target_ids.push(rep_id);
                    }
                    lock_target_ids.sort_unstable();
                    lock_target_ids.dedup();
                    let locked_targets = version_targets::Entity::find()
                        .filter(version_targets::Column::Id.is_in(lock_target_ids))
                        .order_by_asc(version_targets::Column::Id)
                        .lock_exclusive_pg(tx)
                        .all(tx)
                        .await?;
                    let Some(locked_target) =
                        locked_targets.iter().find(|t| t.id == input.target_id)
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Version target {} not found",
                            input.target_id
                        )));
                    };
                    if locked_target.media_item_id != input.media_item_id {
                        return Err(CoreError::Conflict(
                            "Version target was merged or reassigned concurrently".to_string(),
                        ));
                    }
                    // Re-verify inside the write TX after locking `version_targets FOR UPDATE`
                    // that a replaced sibling target did not acquire an active download during
                    // the ffprobe / disk-transfer window.
                    if let Some((_, _, _, _, _, Some(rep_id))) = input.reloc_tx_info {
                        let active_dl_count = tracked_downloads::Entity::find()
                            .filter(tracked_downloads::Column::VersionTargetId.eq(rep_id))
                            .filter(
                                tracked_downloads::Column::State
                                    .is_in(super::super::relocation::ACTIVE_DOWNLOAD_STATES),
                            )
                            .count(tx)
                            .await?;
                        if active_dl_count > 0 {
                            return Err(CoreError::Conflict(format!(
                                "Cannot replace sibling target {rep_id} because it has {active_dl_count} active download(s)"
                            )));
                        }
                    }

                    let mut sorted_ep_ids = input.ep_ids_raw;
                    sorted_ep_ids.sort_unstable();
                    sorted_ep_ids.dedup();

                    let existing_same = media_files::Entity::find()
                        .filter(media_files::Column::VersionTargetId.eq(input.target_id))
                        .filter(media_files::Column::RelativePath.eq(&input.final_rel_path))
                        .one(tx)
                        .await?;

                    let saved = if let Some(row) = existing_same {
                        let mut active: media_files::ActiveModel = row.into();
                        apply_metadata_to_media_file(
                            &mut active,
                            input.size_bytes,
                            &input.meta,
                            input.edition_clean,
                            input.orig_name_clean,
                        );
                        active.update(tx).await?
                    } else {
                        let mut active = media_files::ActiveModel {
                            version_target_id: Set(input.target_id),
                            relative_path: Set(input.final_rel_path.clone()),
                            part_number: Set(None),
                            discovered_at: Set(now),
                            ..Default::default()
                        };
                        apply_metadata_to_media_file(
                            &mut active,
                            input.size_bytes,
                            &input.meta,
                            input.edition_clean,
                            input.orig_name_clean,
                        );
                        active.insert(tx).await?
                    };

                    media_file_episodes::Entity::delete_many()
                        .filter(media_file_episodes::Column::MediaFileId.eq(saved.id))
                        .exec(tx)
                        .await?;
                    for eid in &sorted_ep_ids {
                        media_file_episodes::ActiveModel {
                            media_file_id: Set(saved.id),
                            episode_id: Set(*eid),
                        }
                        .insert(tx)
                        .await?;
                    }

                    if input.replace_existing && !sorted_ep_ids.is_empty() {
                        let other_file_ids: Vec<i64> = media_files::Entity::find()
                            .filter(media_files::Column::VersionTargetId.eq(input.target_id))
                            .filter(media_files::Column::Id.ne(saved.id))
                            .all(tx)
                            .await?
                            .into_iter()
                            .map(|f| f.id)
                            .collect();
                        for f_chunk in other_file_ids.chunks(500) {
                            for ep_chunk in sorted_ep_ids.chunks(500) {
                                media_file_episodes::Entity::delete_many()
                                    .filter(
                                        media_file_episodes::Column::MediaFileId
                                            .is_in(f_chunk.to_vec()),
                                    )
                                    .filter(
                                        media_file_episodes::Column::EpisodeId
                                            .is_in(ep_chunk.to_vec()),
                                    )
                                    .exec(tx)
                                    .await?;
                            }
                        }
                    }

                    let mut delete_ids: Vec<i64> = input
                        .superseded_ids
                        .into_iter()
                        .filter(|&id| id != saved.id)
                        .collect();
                    delete_ids.sort_unstable();
                    delete_ids.dedup();
                    let mut hook_events = Vec::new();
                    if !delete_ids.is_empty() {
                        for &del_id in &delete_ids {
                            for hook in &file_hooks {
                                hook_events.extend(
                                    hook.before_file_deleted_tx(
                                        tx,
                                        marquee_domain::MediaFileId::new(del_id),
                                    )
                                    .await?,
                                );
                            }
                        }
                        media_files::Entity::delete_many()
                            .filter(media_files::Column::Id.is_in(delete_ids))
                            .exec(tx)
                            .await?;
                    }
                    if let Some((
                        new_lib_id,
                        new_rf_id,
                        ref new_folder_path,
                        ref new_label,
                        rule_id,
                        replace_sib_id,
                    )) = input.reloc_tx_info
                    {
                        if let Some(rep_id) = replace_sib_id {
                            for hook in &target_hooks {
                                hook_events.extend(
                                    hook.on_target_replaced_tx(
                                        tx,
                                        VersionTargetId::new(rep_id),
                                        VersionTargetId::new(input.target_id),
                                        LibraryId::new(new_lib_id),
                                    )
                                    .await?,
                                );
                            }
                            version_targets::Entity::delete_by_id(rep_id)
                                .exec(tx)
                                .await?;
                        }
                        if let Some(target_row) =
                            version_targets::Entity::find_by_id(input.target_id)
                                .one(tx)
                                .await?
                        {
                            let mut active: version_targets::ActiveModel = target_row.into();
                            active.library_id = Set(new_lib_id);
                            active.root_folder_id = Set(new_rf_id);
                            active.folder_path = Set(input
                                .updated_standalone_folder_path
                                .clone()
                                .unwrap_or_else(|| new_folder_path.clone()));
                            active.label = Set(new_label.clone());
                            active.routed_by_rule_id = Set(Some(rule_id));
                            active.updated_at = Set(now);
                            active.update(tx).await?;
                        }
                    } else if let Some(ref new_folder_path) = input.updated_standalone_folder_path
                        && let Some(target_row) =
                            version_targets::Entity::find_by_id(input.target_id)
                                .one(tx)
                                .await?
                        && target_row.folder_path != *new_folder_path
                    {
                        let mut active: version_targets::ActiveModel = target_row.into();
                        active.folder_path = Set(new_folder_path.clone());
                        active.updated_at = Set(now);
                        active.update(tx).await?;
                    }

                    recompute_target_rollups(
                        tx,
                        VersionTargetId::new(input.target_id),
                        input.profile.as_ref(),
                        Some(input.ruleset.as_ref()),
                    )
                    .await?;

                    let event_type = if input.is_upgrade {
                        ActivityEventType::Upgraded
                    } else {
                        ActivityEventType::Imported
                    };
                    let mut details_map = json!({
                        "relative_path": input.final_rel_path,
                        "source_path": input.source_path,
                        "transfer_outcome": input.outcome,
                        "replaced_files": input.replaced_rel_paths,
                        "extra_files": input.extra_rel_paths,
                        "size_bytes": input.size_bytes,
                    });
                    if input.copy_fallback_warning
                        && let Some(obj) = details_map.as_object_mut()
                    {
                        obj.insert("copy_fallback_warning".to_string(), json!(true));
                        obj.insert(
                            "warning".to_string(),
                            json!("Hardlink failed and fell back to full file copy (different filesystems or mounts)"),
                        );
                    }
                    if let Some((new_lib_id, _, _, _, rule_id, replace_sib_id)) =
                        input.reloc_tx_info
                        && let Some(obj) = details_map.as_object_mut()
                    {
                        obj.insert(
                            "relocated_from_library_id".to_string(),
                            json!(input.old_library_id),
                        );
                        obj.insert("relocated_to_library_id".to_string(), json!(new_lib_id));
                        obj.insert("routed_by_rule_id".to_string(), json!(rule_id));
                        if let Some(rep_id) = replace_sib_id {
                            obj.insert("replaced_target_id".to_string(), json!(rep_id));
                        }
                    }

                    let history_row = activity_history::ActiveModel {
                        event_type: Set(event_type.as_str().to_string()),
                        media_item_id: Set(Some(input.media_item_id)),
                        version_target_id: Set(Some(input.target_id)),
                        episode_id: Set(input.primary_episode_id),
                        tracked_download_id: Set(input.tracked_download_id),
                        source_title: Set(input.req_source_title.clone()),
                        quality: Set(clean_opt_len(input.meta.quality_tier.clone(), 64)),
                        custom_format_score: Set(input.meta.custom_format_score),
                        protocol: Set(input.protocol_str.clone()),
                        indexer_name: Set(input.indexer_name),
                        download_client_name: Set(input.client_name),
                        details_json: Set(details_map.to_string()),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    crate::acquisition::history::episodes::record_activity_history_episodes_tx(
                        tx,
                        history_row.id,
                        &sorted_ep_ids,
                    )
                    .await?;

                    if let Some(ref old_path_str) = input.old_refresh_path_str {
                        OutboxDispatcher::enqueue_in_tx_debounced_unlocked(
                            tx,
                            OutboxEventInput {
                                topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                                dedup_key: old_refresh_dk,
                                payload: json!({
                                    "event": "delete",
                                    "library_id": LibraryId::new(input.old_library_id),
                                    "media_item_id": MediaItemId::new(input.media_item_id),
                                    "version_target_id": VersionTargetId::new(input.target_id),
                                    "path": old_path_str,
                                }),
                            },
                            crate::outbox::MEDIA_SERVER_REFRESH_DEBOUNCE_SECS,
                        )
                        .await?;
                    }

                    OutboxDispatcher::enqueue_in_tx_debounced_unlocked(
                        tx,
                        OutboxEventInput {
                            topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                            dedup_key: Some(input.refresh_dedup_key),
                            payload: json!({
                                "event": if input.is_upgrade { "upgrade" } else { "import" },
                                "library_id": LibraryId::new(input.library_id),
                                "media_item_id": MediaItemId::new(input.media_item_id),
                                "version_target_id": VersionTargetId::new(input.target_id),
                                "path": input.dest_parent_str,
                            }),
                        },
                        crate::outbox::MEDIA_SERVER_REFRESH_DEBOUNCE_SECS,
                    )
                    .await?;

                    OutboxDispatcher::enqueue_in_tx(
                        tx,
                        OutboxEventInput {
                            topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                            dedup_key: None,
                            payload: json!({
                                "event": if input.is_upgrade { "on_upgrade" } else { "on_import" },
                                "media_item_id": MediaItemId::new(input.media_item_id),
                                "version_target_id": VersionTargetId::new(input.target_id),
                                "title": input.item_title,
                                "source_title": input.req_source_title,
                                "quality": input.meta.quality_tier,
                                "is_upgrade": input.is_upgrade,
                                "relative_path": input.final_rel_path,
                            }),
                        },
                    )
                    .await?;

                    for hook in &target_hooks {
                        hook_events.extend(
                            hook.on_target_changed_tx(tx, VersionTargetId::new(input.target_id))
                                .await?,
                        );
                    }
                    for hook in &file_hooks {
                        hook_events.extend(
                            hook.on_file_imported_tx(
                                tx,
                                VersionTargetId::new(input.target_id),
                                marquee_domain::MediaFileId::new(saved.id),
                                input.is_upgrade,
                            )
                            .await?,
                        );
                    }

                    Ok::<_, CoreError>((
                        saved,
                        ActivityHistoryId::new(history_row.id),
                        hook_events,
                    ))
                })
            })
            .await
    }

    pub(super) fn publish_import_events(
        &self,
        media_item_id: i64,
        item_title: &str,
        tracked_download_id: Option<TrackedDownloadId>,
        is_upgrade: bool,
    ) {
        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: MediaItemId::new(media_item_id),
            reason: if is_upgrade {
                "media.upgraded".to_string()
            } else {
                "media.imported".to_string()
            },
        });

        if let Some(td_id) = tracked_download_id {
            self.events.publish(DomainEvent::DownloadImported {
                tracked_download_id: td_id,
                media_item_id: Some(MediaItemId::new(media_item_id)),
                title: item_title.to_string(),
                is_upgrade,
            });
        }
    }
}

fn apply_metadata_to_media_file(
    active: &mut media_files::ActiveModel,
    size_bytes: i64,
    meta: &ExtractedFileMetadata,
    edition_clean: Option<String>,
    orig_name_clean: Option<String>,
) {
    active.size_bytes = Set(size_bytes);
    active.resolution = Set(clean_opt_len(meta.resolution.clone(), 32));
    active.video_codec = Set(clean_opt_len(meta.video_codec.clone(), 32));
    active.hdr_format = Set(clean_opt_len(meta.hdr_format.clone(), 32));
    active.audio_codec = Set(clean_opt_len(meta.audio_codec.clone(), 32));
    active.audio_channels = Set(clean_opt_len(meta.audio_channels.clone(), 16));
    active.audio_languages = Set(clean_opt_len(meta.audio_languages_csv.clone(), 255));
    active.subtitle_languages = Set(clean_opt_len(meta.subtitle_languages_csv.clone(), 255));
    active.release_group = Set(clean_opt_len(meta.release_group.clone(), 64));
    active.quality_source = Set(clean_opt_len(meta.quality_source.clone(), 32));
    active.quality_tier = Set(clean_opt_len(meta.quality_tier.clone(), 64));
    active.custom_format_score = Set(meta.custom_format_score);
    active.edition = Set(clean_opt_len(edition_clean, 128));
    active.original_filename = Set(orig_name_clean);
    active.revision = Set(clean_opt_len(meta.revision.clone(), 32));
    active.media_info_json = Set(meta.media_info_json.clone());
}
