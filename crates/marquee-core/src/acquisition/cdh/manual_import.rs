//! Manual import execution and path validation for tracked downloads in `NeedsManualImport` state.
//!
//! Owns `AcquisitionService::manual_import_tracked_download`, episode claim reconciliation,
//! and download-root confinement checks. Does *not* own read-only folder scanning (`importer::scan`)
//! or automatic CDH importing (`acquisition::cdh::import_exec`).
//! Invariants: blocks when `read_only_mode` is enabled, rejects `..` traversal, and transitions download state atomically.

use std::path::{Component, Path, PathBuf};

use chrono::Utc;
use marquee_db::entities::{
    active_download_claims, download_clients, indexers, tracked_downloads,
};
use marquee_domain::parser::is_video_file;
use marquee_domain::{
    DownloadEvent, DownloadProtocol, DownloadState, EpisodeId, TrackedDownloadId, VersionTargetId,
};
use marquee_integrations::downloads::{
    QueueItem, apply_remote_path_mappings, client_external_ids_match,
    remote_path_mapping_matches_client,
};
use marquee_integrations::http::redact_urls_in_text;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

use crate::acquisition::AcquisitionService;
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::importer::{ImportFileRequest, ImportFileResult, ImportMode};
use crate::media_fs::{TransferOutcome, ensure_within_root, load_media_management_config};
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

use super::{
    apply_mapped_path, is_seeding_finished, load_tracked_episodes_map,
    relocate_base_dir,
};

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

        let (safe_file_path, live_item) = self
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
            ImportMode::Move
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
                    let already_in_place =
                        imported.transfer_outcome == TransferOutcome::AlreadyInPlace;
                    let auto_cfg: AutomationSettings = self
                        .config_store
                        .get_json(CONFIG_KEY_AUTOMATION)
                        .await
                        .ok()
                        .flatten()
                        .map(|(_, v)| v)
                        .unwrap_or_default();
                    let indexer_opt = match td.indexer_id {
                        Some(iid) => {
                            indexers::Entity::find_by_id(iid)
                                .one(self.db.read().conn())
                                .await
                                .ok()
                                .flatten()
                        }
                        None => None,
                    };

                    let remove_completed = client_row.as_ref().is_some_and(|c| c.remove_completed);
                    let live_status = live_item
                        .as_ref()
                        .map(|i| i.status.to_ascii_lowercase())
                        .unwrap_or_default();
                    let tracked_eps =
                        load_tracked_episodes_map(self.db.read().conn(), std::slice::from_ref(&td))
                            .await
                            .ok()
                            .and_then(|mut map| map.remove(&td.id))
                            .unwrap_or_default();
                    let seeding_eps = if tracked_eps.is_empty() {
                        episode_ids.as_slice()
                    } else {
                        tracked_eps.as_slice()
                    };
                    let seeding_done = live_item.as_ref().is_some_and(|live| {
                        is_seeding_finished(live, seeding_eps, &auto_cfg, indexer_opt.as_ref())
                    });

                    let (event, msg, should_remove_now) = if already_in_place {
                        (
                            DownloadEvent::ImportSucceededFinal,
                            "Manually imported (already in place; skipped client file deletion)",
                            false,
                        )
                    } else if protocol == DownloadProtocol::Torrent
                        && remove_completed
                        && live_item.is_some()
                        && matches!(live_status.as_str(), "seeding" | "completed")
                        && !seeding_done
                    {
                        (
                            DownloadEvent::ImportSucceededSeeding,
                            "Manually imported; seeding in torrent client",
                            false,
                        )
                    } else if protocol == DownloadProtocol::Torrent
                        && remove_completed
                        && live_item.is_some()
                        && seeding_done
                    {
                        (
                            DownloadEvent::ImportSucceededFinal,
                            "Manually imported; seeding goal met",
                            true,
                        )
                    } else {
                        (
                            DownloadEvent::ImportSucceededFinal,
                            "Manually imported",
                            remove_completed && protocol != DownloadProtocol::Torrent,
                        )
                    };

                    let final_state = importing_state
                        .transition(event)
                        .unwrap_or(DownloadState::Imported);
                    let transitioned = self
                        .transition_simple(
                            td.id,
                            importing_state,
                            final_state,
                            Some(msg),
                            Some(Utc::now()),
                        )
                        .await?;

                    if transitioned
                        && should_remove_now
                        && !already_in_place
                        && let Some(ref c) = client_row
                    {
                        let remove_ext_id = live_item
                            .as_ref()
                            .map(|i| i.external_id.clone())
                            .or_else(|| td.external_id.clone())
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty());
                        if let Some(ref ext_id) = remove_ext_id
                            && !self
                                .has_non_terminal_sibling_for_external_id(td.id, c.id, ext_id)
                                .await
                                .unwrap_or(true)
                            && let Ok(adapter) = self.build_client_adapter(c)
                            && let Err(err) = adapter.remove(ext_id, true).await
                        {
                            tracing::warn!(
                                tracked_download_id = td.id,
                                client_name = %c.name,
                                error = %redact_urls_in_text(&err.to_string()),
                                "Manual import failed to remove completed download from client after DB commit"
                            );
                            if protocol == DownloadProtocol::Torrent {
                                let _ = self
                                    .transition_simple(
                                        td.id,
                                        final_state,
                                        DownloadState::ImportedSeeding,
                                        Some("Manually imported; client cleanup pending retry"),
                                        None,
                                    )
                                    .await;
                            }
                        }
                    }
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
    ) -> Result<(PathBuf, Option<QueueItem>), CoreError> {
        let mut allowed_roots: Vec<PathBuf> = Vec::new();
        let mut matched_live_item: Option<QueueItem> = None;
        let mappings = self.load_remote_path_rules().await?;
        if let Some(c) = client_row {
            let cid_str = c.id.to_string();
            if let Some(ref seed_path) = c.seed_relocate_path
                && !seed_path.trim().is_empty()
            {
                let base_seed = relocate_base_dir(seed_path);
                let mapped_seed =
                    apply_remote_path_mappings(&c.base_url, &cid_str, &base_seed, &mappings);
                allowed_roots.push(PathBuf::from(mapped_seed));
            }
            for m in &mappings {
                if remote_path_mapping_matches_client(&m.host, &c.base_url, &cid_str)
                    && !m.local_path.trim().is_empty()
                {
                    allowed_roots.push(PathBuf::from(m.local_path.trim()));
                }
            }
            if let Some(ref ext_id) = td.external_id
                && !ext_id.trim().is_empty()
                && let Ok(adapter) = self.build_client_adapter(c)
                && let Ok(items) = adapter.list_queue().await
                && let Some(mut item) = items
                    .into_iter()
                    .find(|i| client_external_ids_match(i.client_type, &i.external_id, ext_id))
            {
                apply_mapped_path(&c.base_url, &cid_str, &mut item, &mappings);
                if let Some(p) = item
                    .mapped_output_path
                    .clone()
                    .or_else(|| item.remote_output_path.clone())
                {
                    allowed_roots.push(PathBuf::from(p));
                }
                matched_live_item = Some(item);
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

        Ok((safe_file_path, matched_live_item))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::Utc;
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
        let db = crate::connect_migrate_and_bootstrap(&db_url).await.unwrap();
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

    #[tokio::test]
    async fn manual_import_honors_wildcard_rpm_usenet_move_and_torrent_imported_seeding() {
        use marquee_db::entities::remote_path_mappings;
        use serde_json::json;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let dir = tempfile::TempDir::new().unwrap();
        let db_url = format!(
            "sqlite://{}?mode=rwc",
            dir.path().join("manual_rpm_seeding.db").display()
        );
        let db = crate::connect_migrate_and_bootstrap(&db_url).await.unwrap();
        let rt = AppRuntime::new(db.clone(), Arc::new(SecretKey::ephemeral_for_tests()));

        let mut media_cfg = MediaManagementConfig::preset_trash();
        media_cfg.use_ffprobe = false;
        media_cfg.use_hardlinks = true;
        rt.importer
            .update_media_management_config(media_cfg)
            .await
            .unwrap();

        let lib_root = dir.path().join("movies_lib");
        let local_dl_root = dir.path().join("mapped_dl");
        std::fs::create_dir_all(&lib_root).unwrap();
        std::fs::create_dir_all(&local_dl_root).unwrap();

        let usenet_src = local_dl_root.join("Usenet.Movie.2025.1080p.WEB-DL.mkv");
        let torrent_src = local_dl_root.join("Torrent.Movie.2025.1080p.WEB-DL.mkv");
        std::fs::write(&usenet_src, b"usenet-video-data").unwrap();
        std::fs::write(&torrent_src, b"torrent-video-data").unwrap();

        let qbit_srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {
                    "hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "name": "Torrent.Movie.2025.1080p.WEB-DL",
                    "state": "uploading",
                    "size": 1000,
                    "amount_left": 0,
                    "progress": 1.0,
                    "ratio": 0.1,
                    "seeding_time": 60,
                    "content_path": "/remote/dl/Torrent.Movie.2025.1080p.WEB-DL.mkv"
                }
            ])))
            .mount(&qbit_srv)
            .await;

        let now = Utc::now().fixed_offset();
        let lib_root_str = lib_root.to_string_lossy().to_string();
        let local_dl_str = local_dl_root.to_string_lossy().to_string();
        let qbit_uri = qbit_srv.uri();

        let (usenet_td_id, torrent_td_id, target_a_id, target_b_id) = db
            .write_tx(|tx| {
                let lib_root_str = lib_root_str.clone();
                let local_dl_str = local_dl_str.clone();
                let qbit_uri = qbit_uri.clone();
                Box::pin(async move {
                    // Wildcard `*` Remote Path Mapping
                    remote_path_mappings::ActiveModel {
                        host: Set("*".to_string()),
                        remote_path: Set("/remote/dl".to_string()),
                        local_path: Set(local_dl_str),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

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
                        path: Set(lib_root_str),
                        is_default: Set(true),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let m1 = media_items::ActiveModel {
                        media_type: Set("movie".to_string()),
                        title: Set("Usenet Movie".to_string()),
                        sort_title: Set("usenet movie".to_string()),
                        year: Set(Some(2025)),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let t1 = version_targets::ActiveModel {
                        media_item_id: Set(m1.id),
                        library_id: Set(lib.id),
                        root_folder_id: Set(rf.id),
                        label: Set("Default".to_string()),
                        folder_path: Set("Usenet Movie (2025)".to_string()),
                        monitored: Set(true),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let m2 = media_items::ActiveModel {
                        media_type: Set("movie".to_string()),
                        title: Set("Torrent Movie".to_string()),
                        sort_title: Set("torrent movie".to_string()),
                        year: Set(Some(2025)),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let t2 = version_targets::ActiveModel {
                        media_item_id: Set(m2.id),
                        library_id: Set(lib.id),
                        root_folder_id: Set(rf.id),
                        label: Set("Default".to_string()),
                        folder_path: Set("Torrent Movie (2025)".to_string()),
                        monitored: Set(true),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    let sab_client = download_clients::ActiveModel {
                        name: Set("SAB".to_string()),
                        client_type: Set("sabnzbd".to_string()),
                        protocol: Set("usenet".to_string()),
                        base_url: Set("http://sab.local:8080".to_string()),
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

                    let qbit_client = download_clients::ActiveModel {
                        name: Set("qBit".to_string()),
                        client_type: Set("qbittorrent".to_string()),
                        protocol: Set("torrent".to_string()),
                        base_url: Set(qbit_uri),
                        priority: Set(2),
                        enabled: Set(true),
                        remove_completed: Set(true),
                        remove_failed: Set(false),
                        add_paused: Set(false),
                        ignore_tls_errors: Set(false),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    let td_usenet = tracked_downloads::ActiveModel {
                        media_item_id: Set(Some(m1.id)),
                        version_target_id: Set(Some(t1.id)),
                        client_id: Set(Some(sab_client.id)),
                        protocol: Set("usenet".to_string()),
                        release_title: Set("Usenet.Movie.2025.1080p.WEB-DL".to_string()),
                        state: Set(DownloadState::NeedsManualImport.as_str().to_string()),
                        grabbed_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    let td_torrent = tracked_downloads::ActiveModel {
                        media_item_id: Set(Some(m2.id)),
                        version_target_id: Set(Some(t2.id)),
                        client_id: Set(Some(qbit_client.id)),
                        external_id: Set(Some(
                            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
                        )),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Torrent.Movie.2025.1080p.WEB-DL".to_string()),
                        state: Set(DownloadState::NeedsManualImport.as_str().to_string()),
                        grabbed_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    Ok::<_, crate::error::CoreError>((td_usenet.id, td_torrent.id, t1.id, t2.id))
                })
            })
            .await
            .unwrap();

        // 1. Usenet manual import passes wildcard `*` RPM validation and MOVES source file.
        let usenet_res = rt
            .acquisition
            .manual_import_tracked_download(
                TrackedDownloadId::new(usenet_td_id),
                usenet_src.clone(),
                VersionTargetId::new(target_a_id),
                vec![],
            )
            .await
            .unwrap();
        assert_eq!(
            usenet_res.transfer_outcome,
            crate::media_fs::TransferOutcome::Moved
        );
        assert!(!usenet_src.exists(), "Usenet manual import must Move source file");

        // 2. Torrent manual import with remove_completed=true enters ImportedSeeding while seeding.
        let torrent_res = rt
            .acquisition
            .manual_import_tracked_download(
                TrackedDownloadId::new(torrent_td_id),
                torrent_src.clone(),
                VersionTargetId::new(target_b_id),
                vec![],
            )
            .await
            .unwrap();
        assert!(torrent_src.exists(), "Seeding torrent source must remain intact");
        assert!(torrent_res.destination_path.exists());

        let td_torrent_after = tracked_downloads::Entity::find_by_id(torrent_td_id)
            .one(db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            td_torrent_after.state,
            DownloadState::ImportedSeeding.as_str()
        );
    }
}
