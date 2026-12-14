use std::path::{Component, Path, PathBuf};

use chrono::Utc;
use marquee_db::entities::{active_download_claims, download_clients, tracked_downloads};
use marquee_domain::parser::is_video_file;
use marquee_domain::{
    DownloadEvent, DownloadProtocol, DownloadState, EpisodeId, TrackedDownloadId, VersionTargetId,
};
use marquee_integrations::downloads::{blackhole, is_blackhole};
use marquee_integrations::http::redact_urls_in_text;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

use crate::acquisition::AcquisitionService;
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::importer::{ImportFileRequest, ImportFileResult, ImportMode};
use crate::media_fs::{ensure_within_root, load_media_management_config};

use super::apply_mapped_path;

impl AcquisitionService {
    pub async fn manual_import_tracked_download(
        &self,
        tracked_id: TrackedDownloadId,
        file_path: PathBuf,
        target_id: VersionTargetId,
        episode_ids: Vec<EpisodeId>,
    ) -> Result<ImportFileResult, CoreError> {
        let media_cfg = load_media_management_config(&self.config_store).await?;
        if media_cfg.read_only_mode {
            return Err(CoreError::validation(
                "Cannot manually import downloads while read_only_mode is enabled",
                Some("read_only_mode"),
            ));
        }

        if !file_path.is_absolute()
            || file_path
                .components()
                .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(CoreError::validation(
                "Manual import file_path must be a clean absolute path without '..'",
                Some("file_path"),
            ));
        }

        let td = tracked_downloads::Entity::find_by_id(tracked_id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!(
                    "Tracked download {} not found",
                    tracked_id.as_i64()
                ))
            })?;
        let cur_state = td
            .state
            .parse::<DownloadState>()
            .unwrap_or(DownloadState::NeedsManualImport);
        let importing_state = cur_state
            .transition(DownloadEvent::ManualImportStarted)
            .map_err(|e| CoreError::validation(e.to_string(), Some("state")))?;

        let client_row = match td.client_id {
            Some(cid) => {
                download_clients::Entity::find_by_id(cid)
                    .one(self.db.read().conn())
                    .await?
            }
            None => None,
        };

        let safe_file_path = self
            .resolve_manual_import_path(&td, client_row.as_ref(), &file_path)
            .await?;

        if !self
            .transition_simple(
                td.id,
                cur_state,
                importing_state,
                Some("Manual import started"),
                None,
            )
            .await?
        {
            return Err(CoreError::Conflict(format!(
                "Tracked download {} state changed concurrently",
                td.id
            )));
        }

        let protocol = td
            .protocol
            .parse::<DownloadProtocol>()
            .unwrap_or(DownloadProtocol::Torrent);
        let mode = if protocol == DownloadProtocol::Torrent {
            if media_cfg.use_hardlinks {
                ImportMode::HardlinkOrCopy
            } else {
                ImportMode::Copy
            }
        } else {
            ImportMode::Auto
        };
        let res = self
            .importer
            .import_file(ImportFileRequest {
                source_path: safe_file_path,
                version_target_id: target_id,
                episode_ids: episode_ids.clone(),
                mode,
                replace_existing: true,
                tracked_download_id: Some(tracked_id),
                source_title: Some(td.release_title.clone()),
                protocol: Some(protocol),
                indexer_name: td.indexer_name.clone(),
                download_client_name: client_row.as_ref().map(|c| c.name.clone()),
            })
            .await;

        match res {
            Ok(imported) => {
                let remaining_claims = if !episode_ids.is_empty() {
                    let td_id_raw = td.id;
                    let mut claim_keys: Vec<String> = Vec::with_capacity(episode_ids.len() * 2);
                    for eid in &episode_ids {
                        claim_keys.push(format!(
                            "target:{}:ep:{}",
                            target_id.as_i64(),
                            eid.as_i64()
                        ));
                        if let Some(orig_tid) = td.version_target_id
                            && orig_tid != target_id.as_i64()
                        {
                            claim_keys.push(format!("target:{orig_tid}:ep:{}", eid.as_i64()));
                        }
                    }
                    self.db
                        .write_tx(|tx| {
                            let claim_keys = claim_keys.clone();
                            Box::pin(async move {
                                for chunk in claim_keys.chunks(500) {
                                    active_download_claims::Entity::delete_many()
                                        .filter(
                                            active_download_claims::Column::TrackedDownloadId
                                                .eq(td_id_raw),
                                        )
                                        .filter(
                                            active_download_claims::Column::ClaimKey
                                                .is_in(chunk.to_vec()),
                                        )
                                        .exec(tx)
                                        .await?;
                                }
                                let rem = active_download_claims::Entity::find()
                                    .filter(
                                        active_download_claims::Column::TrackedDownloadId
                                            .eq(td_id_raw),
                                    )
                                    .all(tx)
                                    .await?;
                                Ok::<_, CoreError>(rem.len())
                            })
                        })
                        .await?
                } else {
                    0
                };

                if remaining_claims > 0 {
                    let revert = importing_state
                        .transition(DownloadEvent::ImportNeedsManual)
                        .unwrap_or(DownloadState::NeedsManualImport);
                    let _ = self
                        .transition_simple(
                            td.id,
                            importing_state,
                            revert,
                            Some(&format!(
                                "Partially manually imported; {remaining_claims} episode claim(s) remaining"
                            )),
                            None,
                        )
                        .await?;
                } else {
                    let final_state = importing_state
                        .transition(DownloadEvent::ImportSucceededFinal)
                        .unwrap_or(DownloadState::Imported);
                    let _ = self
                        .transition_simple(
                            td.id,
                            importing_state,
                            final_state,
                            Some("Manually imported"),
                            Some(Utc::now()),
                        )
                        .await?;
                }
                self.events.publish(DomainEvent::QueueUpdated);
                Ok(imported)
            }
            Err(err) => {
                let revert = importing_state
                    .transition(DownloadEvent::ImportNeedsManual)
                    .unwrap_or(DownloadState::NeedsManualImport);
                let _ = self
                    .transition_simple(
                        td.id,
                        importing_state,
                        revert,
                        Some(&format!(
                            "Manual import failed: {}",
                            redact_urls_in_text(&err.to_string())
                        )),
                        None,
                    )
                    .await?;
                self.events.publish(DomainEvent::QueueUpdated);
                Err(err)
            }
        }
    }

    async fn resolve_manual_import_path(
        &self,
        td: &tracked_downloads::Model,
        client_row: Option<&download_clients::Model>,
        file_path: &Path,
    ) -> Result<PathBuf, CoreError> {
        let mut allowed_roots: Vec<PathBuf> = Vec::new();
        let mappings = self.load_remote_path_rules().await?;
        if let Some(c) = client_row {
            if let Some(ref seed_path) = c.seed_relocate_path
                && !seed_path.trim().is_empty()
            {
                allowed_roots.push(PathBuf::from(seed_path.trim()));
            }
            let cid_str = c.id.to_string();
            for m in &mappings {
                if m.host == c.base_url || m.host == cid_str {
                    allowed_roots.push(PathBuf::from(m.local_path.trim()));
                }
            }
            if let Some(ref ext_id) = td.external_id
                && !ext_id.trim().is_empty()
                && let Ok(adapter) = self.build_client_adapter(c)
                && let Ok(items) = adapter.list_queue().await
                && let Some(mut item) = items.into_iter().find(|i| {
                    let ext_trimmed = ext_id.trim();
                    i.external_id.eq_ignore_ascii_case(ext_trimmed)
                        || (is_blackhole(i.client_type)
                            && blackhole::matches_external_id(&i.external_id, ext_trimmed))
                })
            {
                apply_mapped_path(&c.base_url, &cid_str, &mut item, &mappings);
                if let Some(p) = item.mapped_output_path.or(item.remote_output_path) {
                    allowed_roots.push(PathBuf::from(p));
                }
            }
        }

        if allowed_roots.is_empty() {
            return Err(CoreError::validation(
                "No allowed download root could be verified for manual import",
                Some("file_path"),
            ));
        }

        let mut confined_path: Option<PathBuf> = None;
        for root in &allowed_roots {
            if let Ok(resolved) = ensure_within_root(root, file_path) {
                confined_path = Some(resolved);
                break;
            }
        }
        let safe_file_path = confined_path.ok_or_else(|| {
            CoreError::validation(
                "Manual import file_path escapes allowed download client roots",
                Some("file_path"),
            )
        })?;

        let check_path = safe_file_path.clone();
        tokio::task::spawn_blocking(move || {
            let meta = std::fs::symlink_metadata(&check_path).map_err(|e| {
                CoreError::validation(
                    format!("Manual import file_path not readable: {e}"),
                    Some("file_path"),
                )
            })?;
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(CoreError::validation(
                    "Manual import file_path must be a non-symlink regular file",
                    Some("file_path"),
                ));
            }
            if !is_video_file(&check_path) {
                return Err(CoreError::validation(
                    "Manual import file_path must be a supported video file",
                    Some("file_path"),
                ));
            }
            Ok::<_, CoreError>(())
        })
        .await
        .map_err(|e| {
            CoreError::Internal(anyhow::anyhow!("Manual import path check panicked: {e}"))
        })??;

        Ok(safe_file_path)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::Utc;
    use marquee_db::DbPools;
    use marquee_db::entities::{
        active_download_claims, download_clients, episodes, libraries, media_items, root_folders,
        seasons, tracked_downloads, version_targets,
    };
    use marquee_domain::naming::MediaManagementConfig;
    use marquee_domain::{DownloadState, EpisodeId, TrackedDownloadId, VersionTargetId};
    use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};

    use crate::{AppRuntime, SecretKey};

    #[tokio::test]
    async fn manual_import_cross_target_deletes_both_original_and_requested_target_claims() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_url = format!(
            "sqlite://{}?mode=rwc",
            dir.path().join("manual_cross_target.db").display()
        );
        let db = DbPools::connect_and_migrate(&db_url).await.unwrap();
        let rt = AppRuntime::new(db.clone(), Arc::new(SecretKey::ephemeral_for_tests()));

        let mut media_cfg = MediaManagementConfig::preset_trash();
        media_cfg.use_ffprobe = false;
        rt.importer
            .update_media_management_config(media_cfg)
            .await
            .unwrap();

        let lib_root = dir.path().join("tv_lib");
        let dl_root = dir.path().join("downloads");
        std::fs::create_dir_all(&lib_root).unwrap();
        std::fs::create_dir_all(&dl_root).unwrap();
        let src_file = dl_root.join("Show.S01E01.1080p.WEB-DL.mkv");
        std::fs::write(&src_file, b"episode-video-bytes").unwrap();

        let now = Utc::now().fixed_offset();
        let lib_root_str = lib_root.to_string_lossy().to_string();
        let dl_root_str = dl_root.to_string_lossy().to_string();

        let (td_id, target_b_id, ep_id) = db
            .write_tx(|tx| {
                let lib_root_str = lib_root_str.clone();
                let dl_root_str = dl_root_str.clone();
                Box::pin(async move {
                    let lib = libraries::ActiveModel {
                        name: Set("TV".to_string()),
                        media_type: Set("series".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let rf = root_folders::ActiveModel {
                        library_id: Set(lib.id),
                        path: Set(lib_root_str),
                        is_default: Set(true),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let media = media_items::ActiveModel {
                        media_type: Set("series".to_string()),
                        title: Set("Show".to_string()),
                        sort_title: Set("show".to_string()),
                        year: Set(Some(2025)),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let season = seasons::ActiveModel {
                        media_item_id: Set(media.id),
                        season_number: Set(1),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let ep = episodes::ActiveModel {
                        media_item_id: Set(media.id),
                        season_id: Set(season.id),
                        season_number: Set(1),
                        episode_number: Set(1),
                        title: Set(Some("Pilot".to_string())),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let target_a = version_targets::ActiveModel {
                        media_item_id: Set(media.id),
                        library_id: Set(lib.id),
                        root_folder_id: Set(rf.id),
                        label: Set("1080p".to_string()),
                        folder_path: Set("Show (2025) [1080p]".to_string()),
                        monitored: Set(true),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let target_b = version_targets::ActiveModel {
                        media_item_id: Set(media.id),
                        library_id: Set(lib.id),
                        root_folder_id: Set(rf.id),
                        label: Set("4K".to_string()),
                        folder_path: Set("Show (2025) [4K]".to_string()),
                        monitored: Set(true),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let client = download_clients::ActiveModel {
                        name: Set("BH".to_string()),
                        client_type: Set("torrent_blackhole".to_string()),
                        protocol: Set("torrent".to_string()),
                        base_url: Set(dl_root_str.clone()),
                        seed_relocate_path: Set(Some(dl_root_str)),
                        priority: Set(1),
                        enabled: Set(true),
                        remove_completed: Set(false),
                        remove_failed: Set(false),
                        add_paused: Set(false),
                        ignore_tls_errors: Set(false),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let td = tracked_downloads::ActiveModel {
                        media_item_id: Set(Some(media.id)),
                        version_target_id: Set(Some(target_a.id)),
                        client_id: Set(Some(client.id)),
                        external_id: Set(Some("Show.S01E01.1080p.WEB-DL".to_string())),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Show.S01E01.1080p.WEB-DL".to_string()),
                        state: Set(DownloadState::NeedsManualImport.as_str().to_string()),
                        grabbed_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    // Original claim belongs to target_a!
                    active_download_claims::ActiveModel {
                        claim_key: Set(format!("target:{}:ep:{}", target_a.id, ep.id)),
                        tracked_download_id: Set(td.id),
                        created_at: Set(now),
                    }
                    .insert(tx)
                    .await?;

                    Ok::<_, crate::error::CoreError>((td.id, target_b.id, ep.id))
                })
            })
            .await
            .unwrap();

        // Manually import into target_b (different from td.version_target_id == target_a).
        rt.acquisition
            .manual_import_tracked_download(
                TrackedDownloadId::new(td_id),
                src_file,
                VersionTargetId::new(target_b_id),
                vec![EpisodeId::new(ep_id)],
            )
            .await
            .unwrap();

        let td_after = tracked_downloads::Entity::find_by_id(td_id)
            .one(db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(td_after.state, DownloadState::Imported.as_str());

        let rem_claims = active_download_claims::Entity::find()
            .filter(active_download_claims::Column::TrackedDownloadId.eq(td_id))
            .all(db.read().conn())
            .await
            .unwrap();
        assert!(
            rem_claims.is_empty(),
            "original target claim must not leak after cross-target manual import"
        );
    }
}
