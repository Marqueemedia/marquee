//! Media file CRUD, episode linkage, rollup recomputation, and on-disk file deletion for `targets`.
//!
//! Owns `TargetService` file operations (`upsert_media_file`, `update_media_file`, `list_media_files`,
//! `delete_media_file`) over `media_files` and `media_file_episodes`. Does *not* own disk scanning
//! (`scanner`) or download importing (`importer`).
//! Invariants: file writes recompute target rollups and invoke `TargetLifecycleHook`s inside
//! `write_tx`, enqueue media-server/notification outbox events atomically, and delete disk files outside `tx`.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use chrono::Utc;
use marquee_domain::{
    EpisodeId, LibraryId, MediaFileId, MediaItemId, QualityProfileId, VersionTargetId,
};
use marquee_db::{PageRequest, Paginated, PgLockExt, acquire_tx_advisory_locks};
use sea_orm::sea_query::{Expr, ExprTrait, OnConflict, Query};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};
use serde_json::json;

use marquee_db::entities::{
    episodes, media_file_episodes, media_files, media_items, root_folders, version_targets,
};
use marquee_db::rollups::{
    load_domain_quality_profile_in_tx, recompute_target_rollups,
    recompute_target_rollups_with_options,
};

use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::media_fs::{
    OUTBOX_TOPIC_MEDIA_SERVER_REFRESH, OUTBOX_TOPIC_NOTIFICATION_DISPATCH, hash_dedup_key,
    load_media_management_config, resolve_target_base_dir_async,
};
use crate::outbox::{MEDIA_SERVER_REFRESH_DEBOUNCE_SECS, OutboxDispatcher, OutboxEventInput};
use super::{MAX_BATCH_INPUT, TargetService};
use super::delete::{DiskFileDeletion, delete_disk_files};
use super::types::{MediaFileListFilter, MediaFileView, UpdateMediaFileInput, UpsertMediaFileInput};
use super::validation::{clean_opt_len, model_to_media_file_view, validate_relative_file_path};

impl TargetService {

    pub async fn upsert_media_file(
        &self,
        input: UpsertMediaFileInput,
    ) -> Result<MediaFileView, CoreError> {
        let rel_path = validate_relative_file_path(&input.relative_path)?;
        if input.size_bytes < 0 {
            return Err(CoreError::validation(
                "size_bytes must not be negative",
                Some("size_bytes"),
            ));
        }

        let ep_ids_raw: Vec<i64> = input
            .episode_ids
            .iter()
            .map(|e| e.as_i64())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if ep_ids_raw.len() > MAX_BATCH_INPUT {
            return Err(CoreError::validation(
                format!("episode_ids cannot exceed {MAX_BATCH_INPUT} items"),
                Some("episode_ids"),
            ));
        }
        let ruleset = self.quality.compiled_ruleset().await?;
        let now = Utc::now().fixed_offset();

        let (file_model, media_item_id, hook_events) = self
            .db
            .write_tx_retry(|tx| {
                let input = input.clone();
                let rel_path = rel_path.clone();
                let ep_ids_raw = ep_ids_raw.clone();
                let ruleset = Arc::clone(&ruleset);
                let target_hooks = self.target_hooks.clone();
                Box::pin(async move {
                    let Some(target) =
                        version_targets::Entity::find_by_id(input.version_target_id.as_i64())
                            .lock_exclusive_pg(tx)
                            .one(tx)
                            .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Version target {} not found",
                            input.version_target_id.as_i64()
                        )));
                    };
                    let profile = match target.quality_profile_id {
                        Some(pid) => {
                            load_domain_quality_profile_in_tx(tx, QualityProfileId::new(pid))
                                .await?
                        }
                        None => None,
                    };

                    if !ep_ids_raw.is_empty() {
                        let matching_eps = episodes::Entity::find()
                            .filter(episodes::Column::Id.is_in(ep_ids_raw.clone()))
                            .filter(episodes::Column::MediaItemId.eq(target.media_item_id))
                            .all(tx)
                            .await?;
                        if matching_eps.len() != ep_ids_raw.len() {
                            return Err(CoreError::validation(
                                "One or more episode_ids do not belong to the target's media item",
                                Some("episode_ids"),
                            ));
                        }
                    }

                    let existing_file = media_files::Entity::find()
                        .filter(media_files::Column::VersionTargetId.eq(target.id))
                        .filter(media_files::Column::RelativePath.eq(&rel_path))
                        .one(tx)
                        .await?;
                    let normalized_flags: Vec<String> = input
                        .indexer_flags
                        .iter()
                        .map(|f| f.trim())
                        .filter(|f| !f.is_empty())
                        .map(str::to_string)
                        .collect();
                    let next_indexer_flags_json = if !normalized_flags.is_empty() {
                        serde_json::to_string(&normalized_flags).ok()
                    } else {
                        existing_file.as_ref().and_then(|f| f.indexer_flags_json.clone())
                    };
                    let next_revision = clean_opt_len(input.revision, 32)
                        .or_else(|| existing_file.as_ref().and_then(|f| f.revision.clone()));
                    let active_model = media_files::ActiveModel {
                        version_target_id: Set(target.id),
                        relative_path: Set(rel_path.clone()),
                        size_bytes: Set(input.size_bytes),
                        part_number: Set(input.part_number),
                        resolution: Set(clean_opt_len(input.resolution, 32)),
                        video_codec: Set(clean_opt_len(input.video_codec, 32)),
                        hdr_format: Set(clean_opt_len(input.hdr_format, 32)),
                        audio_codec: Set(clean_opt_len(input.audio_codec, 32)),
                        audio_channels: Set(clean_opt_len(input.audio_channels, 16)),
                        audio_languages: Set(clean_opt_len(input.audio_languages, 255)),
                        subtitle_languages: Set(clean_opt_len(input.subtitle_languages, 255)),
                        release_group: Set(clean_opt_len(input.release_group, 64)),
                        quality_source: Set(clean_opt_len(input.quality_source, 32)),
                        quality_tier: Set(clean_opt_len(input.quality_tier, 64)),
                        custom_format_score: Set(input.custom_format_score),
                        edition: Set(clean_opt_len(input.edition, 128)),
                        original_filename: Set(clean_opt_len(input.original_filename, 512)),
                        indexer_flags_json: Set(next_indexer_flags_json),
                        revision: Set(next_revision),
                        media_info_json: Set(input.media_info_json),
                        discovered_at: Set(now),
                        ..Default::default()
                    };
                    match media_files::Entity::insert(active_model)
                        .on_conflict(
                            OnConflict::columns([
                                media_files::Column::VersionTargetId,
                                media_files::Column::RelativePath,
                            ])
                            .update_columns([
                                media_files::Column::SizeBytes,
                                media_files::Column::PartNumber,
                                media_files::Column::Resolution,
                                media_files::Column::VideoCodec,
                                media_files::Column::HdrFormat,
                                media_files::Column::AudioCodec,
                                media_files::Column::AudioChannels,
                                media_files::Column::AudioLanguages,
                                media_files::Column::SubtitleLanguages,
                                media_files::Column::ReleaseGroup,
                                media_files::Column::QualitySource,
                                media_files::Column::QualityTier,
                                media_files::Column::CustomFormatScore,
                                media_files::Column::Edition,
                                media_files::Column::OriginalFilename,
                                media_files::Column::IndexerFlagsJson,
                                media_files::Column::Revision,
                                media_files::Column::MediaInfoJson,
                            ])
                            .to_owned(),
                        )
                        .exec(tx)
                        .await
                    {
                        Ok(_) | Err(sea_orm::DbErr::RecordNotInserted) => {}
                        Err(e) => return Err(e.into()),
                    }
                    let saved = media_files::Entity::find()
                        .filter(media_files::Column::VersionTargetId.eq(target.id))
                        .filter(media_files::Column::RelativePath.eq(&rel_path))
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::Internal(anyhow::anyhow!(
                                "Upserted media_file disappeared before lookup"
                            ))
                        })?;

                    media_file_episodes::Entity::delete_many()
                        .filter(media_file_episodes::Column::MediaFileId.eq(saved.id))
                        .exec(tx)
                        .await?;
                    if !ep_ids_raw.is_empty() {
                        let mfe_models: Vec<media_file_episodes::ActiveModel> = ep_ids_raw
                            .iter()
                            .map(|eid| media_file_episodes::ActiveModel {
                                media_file_id: Set(saved.id),
                                episode_id: Set(*eid),
                            })
                            .collect();
                        media_file_episodes::Entity::insert_many(mfe_models)
                            .exec(tx)
                            .await?;
                    }

                    recompute_target_rollups(
                        tx,
                        VersionTargetId::new(target.id),
                        profile.as_ref(),
                        Some(ruleset.as_ref()),
                    )
                    .await?;

                    let mut hook_events = Vec::new();
                    for hook in &target_hooks {
                        hook_events.extend(
                            hook.on_target_changed_tx(tx, VersionTargetId::new(target.id))
                                .await?,
                        );
                    }

                    Ok::<_, CoreError>((
                        saved,
                        MediaItemId::new(target.media_item_id),
                        hook_events,
                    ))
                })
            })
            .await?;

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id,
            reason: "target.file_upserted".to_string(),
        });
        for ev in hook_events {
            self.events.publish(ev);
        }

        Ok(model_to_media_file_view(
            file_model,
            ep_ids_raw.into_iter().map(EpisodeId::new).collect(),
        ))
    }

    pub async fn get_media_file(&self, file_id: MediaFileId) -> Result<MediaFileView, CoreError> {
        let conn = self.db.read().conn();
        let row = media_files::Entity::find_by_id(file_id.as_i64())
            .one(conn)
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Media file {} not found", file_id.as_i64()))
            })?;
        let ep_ids: Vec<EpisodeId> = media_file_episodes::Entity::find()
            .filter(media_file_episodes::Column::MediaFileId.eq(row.id))
            .all(conn)
            .await?
            .into_iter()
            .map(|j| EpisodeId::new(j.episode_id))
            .collect();
        Ok(model_to_media_file_view(row, ep_ids))
    }

    /// Bulk-load media files for a batch of version targets (chunked to avoid SQL parameter limits).
    pub async fn list_media_files_for_targets(
        &self,
        target_ids: &[VersionTargetId],
    ) -> Result<HashMap<VersionTargetId, Vec<MediaFileView>>, CoreError> {
        if target_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let conn = self.db.read().conn();
        let raw_ids: Vec<i64> = target_ids
            .iter()
            .map(|id| id.as_i64())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let mut rows = Vec::new();
        for chunk in raw_ids.chunks(500) {
            let mut batch = media_files::Entity::find()
                .filter(media_files::Column::VersionTargetId.is_in(chunk.to_vec()))
                .order_by_asc(media_files::Column::Id)
                .all(conn)
                .await?;
            rows.append(&mut batch);
        }

        let file_ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
        let mut ep_map: HashMap<i64, Vec<EpisodeId>> = HashMap::new();
        for chunk in file_ids.chunks(500) {
            let joins = media_file_episodes::Entity::find()
                .filter(media_file_episodes::Column::MediaFileId.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for j in joins {
                ep_map
                    .entry(j.media_file_id)
                    .or_default()
                    .push(EpisodeId::new(j.episode_id));
            }
        }

        let mut out: HashMap<VersionTargetId, Vec<MediaFileView>> = HashMap::new();
        for r in rows {
            let tid = VersionTargetId::new(r.version_target_id);
            let eps = ep_map.remove(&r.id).unwrap_or_default();
            out.entry(tid)
                .or_default()
                .push(model_to_media_file_view(r, eps));
        }
        Ok(out)
    }

    pub async fn remove_media_file(&self, file_id: MediaFileId) -> Result<MediaFileView, CoreError> {
        let mm_cfg = load_media_management_config(&self.config_store).await?;
        if mm_cfg.read_only_mode {
            return Err(CoreError::Forbidden(
                "Read-Only Safe Mode is enabled; deleting media files is blocked".to_string(),
            ));
        }

        let ruleset = self.quality.compiled_ruleset().await?;

        let target_id_for_lock = {
            let conn = self.db.read().conn();
            let Some(row) = media_files::Entity::find_by_id(file_id.as_i64())
                .one(conn)
                .await?
            else {
                return Err(CoreError::NotFound(format!(
                    "Media file {} not found",
                    file_id.as_i64()
                )));
            };
            VersionTargetId::new(row.version_target_id)
        };
        let _target_lock = self.target_locks.lock_target(target_id_for_lock).await;

        // Resolve disk path outside the write transaction (never hold write_tx across disk I/O).
        let (disk_deletion, refresh_path_precomputed) = {
            let conn = self.db.read().conn();
            let Some(row) = media_files::Entity::find_by_id(file_id.as_i64())
                .one(conn)
                .await?
            else {
                return Err(CoreError::NotFound(format!(
                    "Media file {} not found",
                    file_id.as_i64()
                )));
            };
            if let Some(target) = version_targets::Entity::find_by_id(row.version_target_id)
                .one(conn)
                .await?
                && let Some(rf) = root_folders::Entity::find_by_id(target.root_folder_id)
                    .one(conn)
                    .await?
            {
                let root_path = PathBuf::from(&rf.path);
                let resolved_refresh =
                    resolve_target_base_dir_async(root_path.clone(), target.folder_path.clone())
                        .await
                        .ok()
                        .map(|(target_dir, _)| {
                            let file_path = target_dir.join(&row.relative_path);
                            (target_dir, file_path)
                        });
                if let Some((target_dir, file_path)) = resolved_refresh {
                    let refresh_str = file_path.to_string_lossy().to_string();
                    let del = if tokio::fs::try_exists(&root_path).await.unwrap_or(false) {
                        Some(DiskFileDeletion {
                            root_path,
                            target_dir,
                            file_path,
                        })
                    } else {
                        None
                    };
                    (del, Some(refresh_str))
                } else {
                    (None, None)
                }
            } else {
                (None, None)
            }
        };

        if let Some(del) = disk_deletion {
            delete_disk_files(&mm_cfg, vec![del]).await?;
        }

        let (deleted_row, media_item_id, ep_ids, file_hook_events) = self
            .db
            .write_tx_retry(|tx| {
                let ruleset = Arc::clone(&ruleset);
                let refresh_path = refresh_path_precomputed.clone();
                let file_hooks = self.file_hooks.clone();
                Box::pin(async move {
                    let refresh_dk = refresh_path
                        .as_deref()
                        .map(|p| hash_dedup_key("ms_refresh:delete", p));
                    if let Some(ref dk) = refresh_dk
                        && let Some(lk) = OutboxDispatcher::dedup_lock_key(
                            OUTBOX_TOPIC_MEDIA_SERVER_REFRESH,
                            Some(dk.as_str()),
                        )
                    {
                        acquire_tx_advisory_locks(tx, &[lk.as_str()]).await?;
                    }
                    let Some(row) = media_files::Entity::find_by_id(file_id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Media file {} not found",
                            file_id.as_i64()
                        )));
                    };
                    // Canonical PG lock order: lock parent `version_targets` FOR UPDATE before
                    // deleting child `media_files` and recomputing rollups.
                    let target = version_targets::Entity::find_by_id(row.version_target_id)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?;
                    let ep_ids: Vec<EpisodeId> = media_file_episodes::Entity::find()
                        .filter(media_file_episodes::Column::MediaFileId.eq(row.id))
                        .all(tx)
                        .await?
                        .into_iter()
                        .map(|j| EpisodeId::new(j.episode_id))
                        .collect();
                    let profile = match target.as_ref().and_then(|t| t.quality_profile_id) {
                        Some(pid) => {
                            load_domain_quality_profile_in_tx(tx, QualityProfileId::new(pid))
                                .await?
                        }
                        None => None,
                    };
                    let media_title = if let Some(ref t) = target {
                        media_items::Entity::find_by_id(t.media_item_id)
                            .one(tx)
                            .await?
                            .map(|m| m.title)
                            .unwrap_or_else(|| format!("Media #{}", t.media_item_id))
                    } else {
                        row.relative_path.clone()
                    };

                    let mut file_hook_events = Vec::new();
                    for hook in &file_hooks {
                        file_hook_events.extend(
                            hook.before_file_deleted_tx(tx, MediaFileId::new(row.id))
                                .await?,
                        );
                    }
                    media_files::Entity::delete_by_id(row.id).exec(tx).await?;
                    if let Some(ref t) = target {
                        recompute_target_rollups_with_options(
                            tx,
                            VersionTargetId::new(t.id),
                            profile.as_ref(),
                            Some(ruleset.as_ref()),
                            true,
                        )
                        .await?;

                        if let Some(ref path_str) = refresh_path {
                            OutboxDispatcher::enqueue_in_tx_debounced_unlocked(
                                tx,
                                OutboxEventInput {
                                    topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                                    dedup_key: refresh_dk,
                                    payload: json!({
                                        "event": "delete",
                                        "library_id": LibraryId::new(t.library_id),
                                        "media_item_id": MediaItemId::new(t.media_item_id),
                                        "version_target_id": VersionTargetId::new(t.id),
                                        "path": path_str,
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
                                    "title": media_title,
                                    "message": format!(
                                        "Deleted file '{}' from '{}'",
                                        row.relative_path, media_title
                                    ),
                                    "media_item_id": MediaItemId::new(t.media_item_id),
                                    "version_target_id": VersionTargetId::new(t.id),
                                    "relative_path": row.relative_path,
                                }),
                            },
                        )
                        .await?;
                    }
                    Ok::<_, CoreError>((
                        row,
                        target.map(|t| MediaItemId::new(t.media_item_id)),
                        ep_ids,
                        file_hook_events,
                    ))
                })
            })
            .await?;

        if let Some(mid) = media_item_id {
            self.events.publish(DomainEvent::MediaUpdated {
                media_item_id: mid,
                reason: "target.file_removed".to_string(),
            });
        }
        for ev in file_hook_events {
            self.events.publish(ev);
        }

        Ok(model_to_media_file_view(deleted_row, ep_ids))
    }

    pub async fn list_files(
        &self,
        filter: MediaFileListFilter,
        page: PageRequest,
    ) -> Result<Paginated<MediaFileView>, CoreError> {
        let conn = self.db.read().conn();
        let norm = page.normalized();
        let mut cond = Condition::all();

        if let Some(tid) = filter.version_target_id {
            cond = cond.add(media_files::Column::VersionTargetId.eq(tid.as_i64()));
        }
        if filter.media_item_id.is_some() || filter.library_id.is_some() {
            let mut target_sub = Query::select();
            target_sub
                .column(version_targets::Column::Id)
                .from(version_targets::Entity);
            if let Some(mid) = filter.media_item_id {
                target_sub.and_where(
                    Expr::col(version_targets::Column::MediaItemId).eq(mid.as_i64()),
                );
            }
            if let Some(lib_id) = filter.library_id {
                target_sub.and_where(
                    Expr::col(version_targets::Column::LibraryId).eq(lib_id.as_i64()),
                );
            }
            cond = cond.add(media_files::Column::VersionTargetId.in_subquery(target_sub));
        }
        if let Some(ep_id) = filter.episode_id {
            let ep_sub = Query::select()
                .column(media_file_episodes::Column::MediaFileId)
                .from(media_file_episodes::Entity)
                .and_where(
                    Expr::col(media_file_episodes::Column::EpisodeId).eq(ep_id.as_i64()),
                )
                .to_owned();
            cond = cond.add(media_files::Column::Id.in_subquery(ep_sub));
        }

        let total = media_files::Entity::find()
            .filter(cond.clone())
            .count(conn)
            .await?;
        let rows = media_files::Entity::find()
            .filter(cond)
            .order_by_asc(media_files::Column::VersionTargetId)
            .order_by_asc(media_files::Column::RelativePath)
            .order_by_asc(media_files::Column::Id)
            .offset(norm.offset)
            .limit(norm.page_size)
            .all(conn)
            .await?;

        let mut ep_map: HashMap<i64, Vec<EpisodeId>> = HashMap::new();
        if !rows.is_empty() {
            let file_ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
            let links = media_file_episodes::Entity::find()
                .filter(media_file_episodes::Column::MediaFileId.is_in(file_ids))
                .order_by_asc(media_file_episodes::Column::EpisodeId)
                .all(conn)
                .await?;
            for link in links {
                ep_map
                    .entry(link.media_file_id)
                    .or_default()
                    .push(EpisodeId::new(link.episode_id));
            }
        }

        let items = rows
            .into_iter()
            .map(|r| {
                let eps = ep_map.remove(&r.id).unwrap_or_default();
                model_to_media_file_view(r, eps)
            })
            .collect();
        Ok(Paginated::new(items, norm, total))
    }

    pub async fn get_file(&self, id: MediaFileId) -> Result<MediaFileView, CoreError> {
        let conn = self.db.read().conn();
        let Some(row) = media_files::Entity::find_by_id(id.as_i64())
            .one(conn)
            .await?
        else {
            return Err(CoreError::NotFound(format!(
                "Media file {} not found",
                id.as_i64()
            )));
        };
        let eps: Vec<EpisodeId> = media_file_episodes::Entity::find()
            .filter(media_file_episodes::Column::MediaFileId.eq(row.id))
            .order_by_asc(media_file_episodes::Column::EpisodeId)
            .all(conn)
            .await?
            .into_iter()
            .map(|l| EpisodeId::new(l.episode_id))
            .collect();
        Ok(model_to_media_file_view(row, eps))
    }

    pub async fn update_file(
        &self,
        id: MediaFileId,
        input: UpdateMediaFileInput,
    ) -> Result<MediaFileView, CoreError> {
        let ruleset = self.quality.compiled_ruleset().await?;
        let (saved, media_item_id, ep_ids) = self
            .db
            .write_tx_retry(|tx| {
                let input = input.clone();
                let ruleset = Arc::clone(&ruleset);
                Box::pin(async move {
                    let Some(existing) = media_files::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Media file {} not found",
                            id.as_i64()
                        )));
                    };
                    let target_id = existing.version_target_id;
                    // Canonical PG lock order: lock parent `version_targets` FOR UPDATE before
                    // mutating child `media_files` and recomputing rollups.
                    let target = version_targets::Entity::find_by_id(target_id)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?;
                    let mut active: media_files::ActiveModel = existing.into();
                    if let Some(v) = input.quality_tier {
                        active.quality_tier = Set(clean_opt_len(v, 64));
                    }
                    if let Some(v) = input.quality_source {
                        active.quality_source = Set(clean_opt_len(v, 32));
                    }
                    if let Some(v) = input.resolution {
                        active.resolution = Set(clean_opt_len(v, 32));
                    }
                    if let Some(v) = input.edition {
                        active.edition = Set(clean_opt_len(v, 128));
                    }
                    if let Some(v) = input.release_group {
                        active.release_group = Set(clean_opt_len(v, 64));
                    }
                    if let Some(v) = input.audio_languages {
                        active.audio_languages = Set(clean_opt_len(v, 255));
                    }
                    if let Some(v) = input.subtitle_languages {
                        active.subtitle_languages = Set(clean_opt_len(v, 255));
                    }
                    let saved = active.update(tx).await?;
                    let ep_ids: Vec<EpisodeId> = media_file_episodes::Entity::find()
                        .filter(media_file_episodes::Column::MediaFileId.eq(saved.id))
                        .order_by_asc(media_file_episodes::Column::EpisodeId)
                        .all(tx)
                        .await?
                        .into_iter()
                        .map(|l| EpisodeId::new(l.episode_id))
                        .collect();

                    if let Some(ref t) = target {
                        let profile = match t.quality_profile_id {
                            Some(pid) => {
                                load_domain_quality_profile_in_tx(tx, QualityProfileId::new(pid))
                                    .await?
                            }
                            None => None,
                        };
                        recompute_target_rollups_with_options(
                            tx,
                            VersionTargetId::new(t.id),
                            profile.as_ref(),
                            Some(ruleset.as_ref()),
                            true,
                        )
                        .await?;
                    }

                    Ok::<_, CoreError>((
                        saved,
                        target.map(|t| MediaItemId::new(t.media_item_id)),
                        ep_ids,
                    ))
                })
            })
            .await?;

        if let Some(mid) = media_item_id {
            self.events.publish(DomainEvent::MediaUpdated {
                media_item_id: mid,
                reason: "target.file_updated".to_string(),
            });
        }

        Ok(model_to_media_file_view(saved, ep_ids))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use async_trait::async_trait;
    use chrono::Utc;
    use marquee_db::entities::{libraries, media_files, media_items, root_folders, version_targets};
    use sea_orm::{ActiveModelTrait, DatabaseTransaction, Set};
    use tempfile::TempDir;

    use super::*;
    use crate::hooks::FileLifecycleHook;
    use crate::settings::SettingsService;
    use crate::{ConfigStore, EventBus, QualityService};

    struct RecordingFileHook {
        deleted_called: Arc<AtomicBool>,
    }

    #[async_trait]
    impl FileLifecycleHook for RecordingFileHook {
        async fn before_file_deleted_tx(
            &self,
            _tx: &DatabaseTransaction,
            _media_file_id: MediaFileId,
        ) -> Result<Vec<DomainEvent>, CoreError> {
            self.deleted_called.store(true, Ordering::SeqCst);
            Ok(Vec::new())
        }
    }

    #[tokio::test]
    async fn file_lifecycle_hook_fires_before_media_file_delete() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("file_hook.db");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let key = Arc::new(crate::crypto::SecretKey::ephemeral_for_tests());
        let cfg = ConfigStore::new(pools.clone(), key);
        let events = EventBus::new();
        let quality = QualityService::new(pools.clone());
        let _settings = SettingsService::new(
            cfg.clone(),
            marquee_integrations::HttpClientFactory::new_default(),
        );
        let deleted_called = Arc::new(AtomicBool::new(false));
        let targets = TargetService::new(pools.clone(), quality, cfg, events).with_file_hook(
            Arc::new(RecordingFileHook {
                deleted_called: Arc::clone(&deleted_called),
            }),
        );

        let now = Utc::now().fixed_offset();
        let rf_path = dir.path().to_string_lossy().to_string();
        let file_id = pools
            .write_tx(|tx| {
                Box::pin(async move {
                    let lib = libraries::ActiveModel {
                        name: Set("Movies".to_string()),
                        media_type: Set("movie".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let rf = root_folders::ActiveModel {
                        library_id: Set(lib.id),
                        path: Set(rf_path),
                        is_default: Set(true),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let item = media_items::ActiveModel {
                        media_type: Set("movie".to_string()),
                        title: Set("Hook Movie".to_string()),
                        sort_title: Set("hook movie".to_string()),
                        status: Set("released".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let tgt = version_targets::ActiveModel {
                        media_item_id: Set(item.id),
                        library_id: Set(lib.id),
                        root_folder_id: Set(rf.id),
                        label: Set("1080p".to_string()),
                        folder_path: Set("Hook Movie".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let mf = media_files::ActiveModel {
                        version_target_id: Set(tgt.id),
                        relative_path: Set("hook.mkv".to_string()),
                        size_bytes: Set(1024),
                        discovered_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<_, CoreError>(mf.id)
                })
            })
            .await
            .unwrap();

        targets
            .remove_media_file(MediaFileId::new(file_id))
            .await
            .unwrap();
        assert!(deleted_called.load(Ordering::SeqCst));
    }
}
