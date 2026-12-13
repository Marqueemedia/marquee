use std::path::{Component, Path, PathBuf};

use chrono::Utc;
use marquee_db::entities::{active_download_claims, download_clients, tracked_downloads};
use marquee_domain::parser::is_video_file;
use marquee_domain::{
    DownloadEvent, DownloadProtocol, DownloadState, EpisodeId, TrackedDownloadId, VersionTargetId,
};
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
                    let claim_keys: Vec<String> = episode_ids
                        .iter()
                        .map(|eid| format!("target:{}:ep:{}", target_id.as_i64(), eid.as_i64()))
                        .collect();
                    self.db
                        .write_tx(|tx| {
                            let claim_keys = claim_keys.clone();
                            Box::pin(async move {
                                active_download_claims::Entity::delete_many()
                                    .filter(
                                        active_download_claims::Column::TrackedDownloadId
                                            .eq(td_id_raw),
                                    )
                                    .filter(
                                        active_download_claims::Column::ClaimKey.is_in(claim_keys),
                                    )
                                    .exec(tx)
                                    .await?;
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
                && let Some(mut item) = items
                    .into_iter()
                    .find(|i| i.external_id.eq_ignore_ascii_case(ext_id.trim()))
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
