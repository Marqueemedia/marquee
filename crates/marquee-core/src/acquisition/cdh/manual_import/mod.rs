//! Manual import execution and path validation for tracked downloads in `NeedsManualImport` state.
//!
//! Owns `AcquisitionService::manual_import_tracked_download`, episode claim reconciliation,
//! and download-root confinement checks. Does *not* own read-only folder scanning (`importer::scan`)
//! or automatic CDH importing (`acquisition::cdh::import_exec`).
//! Invariants: blocks when `read_only_mode` is enabled, rejects `..` traversal, bounds client
//! lookups to 15s, skips empty `relocate_base_dir` roots, and transitions download state atomically.

#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::time::Duration as StdDuration;

use marquee_db::entities::{
    active_download_claims, activity_history, download_clients, indexers, tracked_downloads,
};
use marquee_domain::parser::{is_anime_extra_filename, is_video_file};
use marquee_domain::{
    DownloadEvent, DownloadProtocol, DownloadState, EpisodeId, TrackedDownloadId, VersionTargetId,
};
use marquee_integrations::downloads::{
    QueueItem, apply_remote_path_mappings, client_external_ids_match,
    remote_path_mapping_matches_client,
};
use marquee_integrations::http::redact_urls_in_text;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

use crate::acquisition::{AcquisitionService, SQL_IN_CHUNK_SIZE};
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::importer::{ImportFileRequest, ImportFileResult, ImportMode};
use crate::media_fs::{
    TransferOutcome, ensure_within_root, is_ignored_video_extra_filename,
    is_probable_sample_filename, load_media_management_config,
};
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

use super::discovery::validate_output_path_safety;
use super::finalize::FinalizeImportedRequest;
use super::{apply_mapped_path, load_tracked_episodes_map, relocate_base_dir};

const CLIENT_LOOKUP_TIMEOUT: StdDuration = StdDuration::from_secs(15);

impl AcquisitionService {
    pub async fn manual_import_tracked_download(
        &self,
        tracked_id: TrackedDownloadId,
        file_path: PathBuf,
        target_id: VersionTargetId,
        episode_ids: Vec<EpisodeId>,
    ) -> Result<ImportFileResult, CoreError> {
        self.manual_import_tracked_download_with_options(
            tracked_id,
            file_path,
            target_id,
            episode_ids,
            false,
        )
        .await
    }

    pub async fn manual_import_tracked_download_with_options(
        &self,
        tracked_id: TrackedDownloadId,
        file_path: PathBuf,
        target_id: VersionTargetId,
        episode_ids: Vec<EpisodeId>,
        keep_open: bool,
    ) -> Result<ImportFileResult, CoreError> {
        let media_cfg = load_media_management_config(&self.config_store).await?;
        if media_cfg.read_only_mode {
            return Err(CoreError::Forbidden(
                "Cannot manually import downloads while read_only_mode is enabled".to_string(),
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

        let (safe_file_path, live_item, client_live_items, mappings) = self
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
        let source_path = safe_file_path.clone();
        let res = self
            .importer
            .import_file(ImportFileRequest {
                source_path,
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
                let authoritative_root = live_item.as_ref().and_then(|i| {
                    i.mapped_output_path
                        .as_deref()
                        .or(i.remote_output_path.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(PathBuf::from)
                });
                let has_authoritative_pack_root = authoritative_root.is_some();
                let other_video_paths: Option<Vec<String>> = if !episode_ids.is_empty() {
                    let check_file = safe_file_path.clone();
                    let check_root = authoritative_root
                        .or_else(|| safe_file_path.parent().map(Path::to_path_buf));
                    tokio::task::spawn_blocking(move || {
                        let root = check_root?;
                        let meta = std::fs::symlink_metadata(&root).ok()?;
                        if !meta.is_dir() {
                            return Some(Vec::new());
                        }
                        let imported_canon = std::fs::canonicalize(&check_file).ok();
                        let paths: Vec<String> = walkdir::WalkDir::new(&root)
                            .follow_links(false)
                            .max_depth(6)
                            .into_iter()
                            .filter_entry(|e| e.depth() == 0 || !e.file_type().is_symlink())
                            .filter_map(Result::ok)
                            .filter_map(|e| {
                                if e.depth() == 0 || !e.file_type().is_file() {
                                    return None;
                                }
                                let p = e.path();
                                if !is_video_file(p) {
                                    return None;
                                }
                                if p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                                    is_probable_sample_filename(n)
                                        || is_ignored_video_extra_filename(n)
                                        || is_anime_extra_filename(n)
                                }) {
                                    return None;
                                }
                                let canon = std::fs::canonicalize(p).ok();
                                if imported_canon.is_some() && canon == imported_canon {
                                    return None;
                                }
                                Some(
                                    canon
                                        .unwrap_or_else(|| p.to_path_buf())
                                        .to_string_lossy()
                                        .into_owned(),
                                )
                            })
                            .collect();
                        Some(paths)
                    })
                    .await
                    .unwrap_or(None)
                } else {
                    Some(Vec::new())
                };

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
                    let was_moved = imported.transfer_outcome == TransferOutcome::Moved;
                    let other_video_count = other_video_paths.as_ref().map(Vec::len);
                    self.db
                        .write_tx(|tx| {
                            let claim_keys = claim_keys.clone();
                            let other_video_paths = other_video_paths.clone();
                            Box::pin(async move {
                                let existing_claims = active_download_claims::Entity::find()
                                    .filter(
                                        active_download_claims::Column::TrackedDownloadId
                                            .eq(td_id_raw),
                                    )
                                    .all(tx)
                                    .await?;
                                if !existing_claims.is_empty() {
                                    // Only wipe all claims when we verified the authoritative
                                    // download root is completely empty after a Move.
                                    if has_authoritative_pack_root
                                        && was_moved
                                        && other_video_count == Some(0)
                                        && !keep_open
                                    {
                                        active_download_claims::Entity::delete_many()
                                            .filter(
                                                active_download_claims::Column::TrackedDownloadId
                                                    .eq(td_id_raw),
                                            )
                                            .exec(tx)
                                            .await?;
                                        return Ok::<_, CoreError>(0usize);
                                    }
                                    if !claim_keys.is_empty() {
                                        for chunk in claim_keys.chunks(SQL_IN_CHUNK_SIZE) {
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
                                    }
                                    let rem = active_download_claims::Entity::find()
                                        .filter(
                                            active_download_claims::Column::TrackedDownloadId
                                                .eq(td_id_raw),
                                        )
                                        .all(tx)
                                        .await?;
                                    return Ok::<_, CoreError>(rem.len());
                                }
                                if was_moved {
                                    return Ok::<_, CoreError>(other_video_count.unwrap_or(1));
                                }
                                match other_video_paths {
                                    None => Ok::<_, CoreError>(1usize),
                                    Some(other_paths) if other_paths.is_empty() => {
                                        Ok::<_, CoreError>(0usize)
                                    }
                                    Some(other_paths) => {
                                        let rows = activity_history::Entity::find()
                                            .filter(
                                                activity_history::Column::TrackedDownloadId
                                                    .eq(td_id_raw),
                                            )
                                            .filter(
                                                activity_history::Column::EventType
                                                    .is_in(["imported", "upgraded"]),
                                            )
                                            .all(tx)
                                            .await?;
                                        let mut imported_sources = HashSet::new();
                                        for row in rows {
                                            if let Ok(v) = serde_json::from_str::<serde_json::Value>(
                                                &row.details_json,
                                            ) {
                                                if let Some(sp) =
                                                    v.get("source_path").and_then(|p| p.as_str())
                                                {
                                                    imported_sources.insert(sp.to_string());
                                                } else if let Some(rp) =
                                                    v.get("relative_path").and_then(|p| p.as_str())
                                                {
                                                    imported_sources.insert(rp.to_string());
                                                }
                                            }
                                        }
                                        let unimported = other_paths
                                            .iter()
                                            .filter(|p| !imported_sources.contains(*p))
                                            .count();
                                        Ok::<_, CoreError>(unimported)
                                    }
                                }
                            })
                        })
                        .await?
                } else {
                    0
                };

                if keep_open || remaining_claims > 0 {
                    let revert = importing_state
                        .transition(DownloadEvent::ImportNeedsManual)
                        .unwrap_or(DownloadState::NeedsManualImport);
                    let status_msg = if remaining_claims > 0 {
                        format!(
                            "Partially manually imported; {remaining_claims} episode claim(s) remaining"
                        )
                    } else {
                        "Partially manually imported; awaiting remaining files".to_string()
                    };
                    let _ = self
                        .transition_simple(
                            td.id,
                            importing_state,
                            revert,
                            Some(&status_msg),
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
                    let finalize_output_path = live_item
                        .as_ref()
                        .and_then(|i| {
                            i.mapped_output_path
                                .as_deref()
                                .or(i.remote_output_path.as_deref())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(PathBuf::from)
                        })
                        .unwrap_or_else(|| safe_file_path.clone());
                    let _ = self
                        .finalize_imported_tracked_download(FinalizeImportedRequest {
                            td: &td,
                            importing_state,
                            client_row: client_row.as_ref(),
                            live_item: live_item.as_ref(),
                            existing_adapter: None,
                            client_live_items: client_live_items.as_deref(),
                            mappings: &mappings,
                            seeding_eps,
                            indexer_opt: indexer_opt.as_ref(),
                            output_path: &finalize_output_path,
                            allow_local_cleanup: true,
                            any_already_in_place: already_in_place,
                            read_only_mode: media_cfg.read_only_mode,
                            auto_cfg: &auto_cfg,
                            status_prefix: "Manually imported",
                        })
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
    ) -> Result<
        (
            PathBuf,
            Option<QueueItem>,
            Option<Vec<QueueItem>>,
            Vec<marquee_integrations::downloads::RemotePathMappingRule>,
        ),
        CoreError,
    > {
        let mut allowed_roots: Vec<PathBuf> = Vec::new();
        let mut matched_live_item: Option<QueueItem> = None;
        let mut mapped_queue_items: Option<Vec<QueueItem>> = None;
        let mappings = self.load_remote_path_rules().await?;
        if let Some(c) = client_row {
            let cid_str = c.id.to_string();
            if let Some(ref seed_path) = c.seed_relocate_path
                && !seed_path.trim().is_empty()
            {
                let base_seed = relocate_base_dir(seed_path);
                if !base_seed.is_empty() {
                    let mapped_seed =
                        apply_remote_path_mappings(&c.base_url, &cid_str, &base_seed, &mappings);
                    let mapped_trimmed = mapped_seed.trim();
                    let mapped_path = PathBuf::from(mapped_trimmed);
                    if !mapped_trimmed.is_empty()
                        && mapped_path.parent().is_some()
                        && !crate::media_fs::is_forbidden_system_path_async(mapped_path.clone())
                            .await?
                    {
                        allowed_roots.push(mapped_path);
                    }
                }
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
            {
                let ext_trimmed = ext_id.trim().to_string();
                let queue_items =
                    match tokio::time::timeout(CLIENT_LOOKUP_TIMEOUT, adapter.list_queue()).await {
                        Ok(Ok(mut items)) => {
                            for it in &mut items {
                                apply_mapped_path(&c.base_url, &cid_str, it, &mappings);
                            }
                            Some(items)
                        }
                        Ok(Err(_)) | Err(_) => None,
                    };
                let found_live = queue_items.as_ref().and_then(|items| {
                    items
                        .iter()
                        .find(|i| {
                            client_external_ids_match(i.client_type, &i.external_id, &ext_trimmed)
                        })
                        .cloned()
                });
                mapped_queue_items = queue_items.clone();
                let found_live = match found_live {
                    Some(item) => Some(item),
                    None => tokio::time::timeout(
                        CLIENT_LOOKUP_TIMEOUT,
                        adapter.lookup_missing_ids(std::slice::from_ref(&ext_trimmed)),
                    )
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .and_then(|items| {
                        items.into_iter().find(|i| {
                            client_external_ids_match(i.client_type, &i.external_id, &ext_trimmed)
                        })
                    }),
                };
                if let Some(mut item) = found_live {
                    apply_mapped_path(&c.base_url, &cid_str, &mut item, &mappings);
                    if let Some(p) = item
                        .mapped_output_path
                        .clone()
                        .or_else(|| item.remote_output_path.clone())
                    {
                        allowed_roots.push(PathBuf::from(p));
                    }
                    matched_live_item = Some(item);
                } else if allowed_roots.is_empty()
                    && let Some(items) = queue_items
                {
                    // Same-host fallback when the item aged out of client history without RPM/relocate roots.
                    for mut other in items {
                        apply_mapped_path(&c.base_url, &cid_str, &mut other, &mappings);
                        if let Some(raw) = other
                            .mapped_output_path
                            .as_deref()
                            .or(other.remote_output_path.as_deref())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            let p = Path::new(raw);
                            if let Some(parent) = p.parent()
                                && parent.is_absolute()
                                && validate_output_path_safety(parent, self.data_dir.as_deref())
                                    .is_ok()
                                && !allowed_roots.iter().any(|r| r == parent)
                            {
                                allowed_roots.push(parent.to_path_buf());
                            }
                        }
                    }
                }
            }
        }

        if allowed_roots.is_empty() {
            return Err(CoreError::validation(
                "No allowed download root could be verified for manual import",
                Some("file_path"),
            ));
        }

        let file_path_owned = file_path.to_path_buf();
        let data_dir = self.data_dir.clone();
        let safe_file_path = tokio::task::spawn_blocking(move || {
            let mut confined_path: Option<PathBuf> = None;
            for root in &allowed_roots {
                if let Ok(resolved) = ensure_within_root(root, &file_path_owned) {
                    confined_path = Some(resolved);
                    break;
                }
                if let Ok(root_meta) = std::fs::symlink_metadata(root)
                    && !root_meta.file_type().is_symlink()
                    && root_meta.file_type().is_file()
                    && let Ok(file_meta) = std::fs::symlink_metadata(&file_path_owned)
                    && !file_meta.file_type().is_symlink()
                    && file_meta.file_type().is_file()
                    && let (Ok(root_canon), Ok(file_canon)) = (
                        std::fs::canonicalize(root),
                        std::fs::canonicalize(&file_path_owned),
                    )
                    && root_canon == file_canon
                {
                    confined_path = Some(file_canon);
                    break;
                }
            }
            let resolved = confined_path.ok_or_else(|| {
                CoreError::validation(
                    "Manual import file_path escapes allowed download client roots",
                    Some("file_path"),
                )
            })?;
            validate_output_path_safety(&resolved, data_dir.as_deref())?;
            let meta = std::fs::symlink_metadata(&resolved).map_err(|e| {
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
            if !is_video_file(&resolved) {
                return Err(CoreError::validation(
                    "Manual import file_path must be a supported video file",
                    Some("file_path"),
                ));
            }
            Ok::<_, CoreError>(resolved)
        })
        .await
        .map_err(|e| {
            CoreError::Internal(anyhow::anyhow!("Manual import path check panicked: {e}"))
        })??;

        Ok((safe_file_path, matched_live_item, mapped_queue_items, mappings))
    }
}
