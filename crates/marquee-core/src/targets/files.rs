use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use chrono::Utc;
use marquee_domain::{
    EpisodeId, LibraryId, MediaFileId, MediaItemId, QualityProfileId, VersionTargetId,
};
use sea_orm::sea_query::OnConflict;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use serde_json::json;

use marquee_db::entities::{
    episodes, media_file_episodes, media_files, media_items, root_folders, version_targets,
};
use marquee_db::rollups::{load_domain_quality_profile_in_tx, recompute_target_rollups};

use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::media_fs::{
    OUTBOX_TOPIC_MEDIA_SERVER_REFRESH, OUTBOX_TOPIC_NOTIFICATION_DISPATCH, hash_dedup_key,
    load_media_management_config, resolve_target_base_dir,
};
use crate::outbox::{MEDIA_SERVER_REFRESH_DEBOUNCE_SECS, OutboxDispatcher, OutboxEventInput};
use super::{MAX_BATCH_INPUT, TargetService};
use super::crud::{DiskFileDeletion, delete_disk_files};
use super::types::{MediaFileView, UpsertMediaFileInput};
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

        let (file_model, media_item_id) = self
            .db
            .write_tx(|tx| {
                let input = input.clone();
                let rel_path = rel_path.clone();
                let ep_ids_raw = ep_ids_raw.clone();
                let ruleset = Arc::clone(&ruleset);
                Box::pin(async move {
                    let Some(target) =
                        version_targets::Entity::find_by_id(input.version_target_id.as_i64())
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

                    Ok::<_, CoreError>((saved, MediaItemId::new(target.media_item_id)))
                })
            })
            .await?;

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id,
            reason: "target.file_upserted".to_string(),
        });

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

        // Resolve disk path outside the write transaction (never hold write_tx across disk I/O).
        let disk_deletion = {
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
                if tokio::fs::try_exists(&root_path).await.unwrap_or(false) {
                    let (target_dir, _) = resolve_target_base_dir(&root_path, &target.folder_path)?;
                    let file_path = target_dir.join(&row.relative_path);
                    Some(DiskFileDeletion {
                        root_path,
                        target_dir,
                        file_path,
                    })
                } else {
                    None
                }
            } else {
                None
            }
        };

        if let Some(del) = disk_deletion {
            delete_disk_files(&mm_cfg, vec![del]).await?;
        }

        let (deleted_row, media_item_id, ep_ids) = self
            .db
            .write_tx(|tx| {
                let ruleset = Arc::clone(&ruleset);
                Box::pin(async move {
                    let Some(row) = media_files::Entity::find_by_id(file_id.as_i64())
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Media file {} not found",
                            file_id.as_i64()
                        )));
                    };
                    let ep_ids: Vec<EpisodeId> = media_file_episodes::Entity::find()
                        .filter(media_file_episodes::Column::MediaFileId.eq(row.id))
                        .all(tx)
                        .await?
                        .into_iter()
                        .map(|j| EpisodeId::new(j.episode_id))
                        .collect();
                    let target = version_targets::Entity::find_by_id(row.version_target_id)
                        .one(tx)
                        .await?;
                    let profile = match target.as_ref().and_then(|t| t.quality_profile_id) {
                        Some(pid) => {
                            load_domain_quality_profile_in_tx(tx, QualityProfileId::new(pid))
                                .await?
                        }
                        None => None,
                    };
                    let refresh_path = if let Some(ref t) = target
                        && let Some(rf) = root_folders::Entity::find_by_id(t.root_folder_id)
                            .one(tx)
                            .await?
                    {
                        let root_path = PathBuf::from(&rf.path);
                        resolve_target_base_dir(&root_path, &t.folder_path)
                            .ok()
                            .map(|(target_dir, _)| {
                                target_dir
                                    .join(&row.relative_path)
                                    .to_string_lossy()
                                    .to_string()
                            })
                    } else {
                        None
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

                    media_files::Entity::delete_by_id(row.id).exec(tx).await?;
                    if let Some(ref t) = target {
                        recompute_target_rollups(
                            tx,
                            VersionTargetId::new(t.id),
                            profile.as_ref(),
                            Some(ruleset.as_ref()),
                        )
                        .await?;

                        if let Some(ref path_str) = refresh_path {
                            OutboxDispatcher::enqueue_in_tx_debounced(
                                tx,
                                OutboxEventInput {
                                    topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                                    dedup_key: Some(hash_dedup_key("ms_refresh:delete", path_str)),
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

        Ok(model_to_media_file_view(deleted_row, ep_ids))
    }
}
