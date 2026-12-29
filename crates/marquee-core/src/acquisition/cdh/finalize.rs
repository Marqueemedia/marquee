//! Shared post-import finalization for tracked downloads across automatic CDH, manual import,
//! and path-scoped scans.
//!
//! Owns `FinalizeImportedRequest` and `AcquisitionService::finalize_imported_tracked_download`:
//! seeding-completion checks (including local-filesystem clients like `TorrentBlackhole`),
//! atomic CAS state transition with Cross-Seed outbox enqueueing, sibling-aware
//! `post_import_category` updates, and post-import download-client cleanup.
//! Does *not* own file discovery (`discovery`), transfer (`import_exec`), or state-transition
//! primitives (`transitions`).
//! Invariant: commits the DB state transition + outbox event before calling client `remove()`.

use std::path::Path;

use chrono::Utc;
use marquee_db::entities::{download_clients, indexers, remote_path_mappings, root_folders, tracked_downloads};
use marquee_domain::{DownloadClientType, DownloadEvent, DownloadProtocol, DownloadState, EpisodeId};
use marquee_integrations::downloads::{
    DownloadClient, QueueItem, RemotePathMappingRule, client_capabilities,
};
use marquee_integrations::http::redact_secrets_in_text;
use sea_orm::EntityTrait;

use crate::acquisition::AcquisitionService;
use crate::error::CoreError;
use crate::settings::AutomationSettings;

use super::discovery::validate_output_path_safety;
use super::{build_cross_seed_outbox_event, is_seeding_finished};

pub(super) struct FinalizeImportedRequest<'a> {
    pub(super) td: &'a tracked_downloads::Model,
    pub(super) importing_state: DownloadState,
    pub(super) client_row: Option<&'a download_clients::Model>,
    pub(super) live_item: Option<&'a QueueItem>,
    pub(super) existing_adapter: Option<&'a dyn DownloadClient>,
    pub(super) client_live_items: Option<&'a [QueueItem]>,
    pub(super) mappings: &'a [RemotePathMappingRule],
    pub(super) seeding_eps: &'a [EpisodeId],
    pub(super) indexer_opt: Option<&'a indexers::Model>,
    pub(super) output_path: &'a Path,
    pub(super) allow_local_cleanup: bool,
    pub(super) any_already_in_place: bool,
    pub(super) read_only_mode: bool,
    pub(super) auto_cfg: &'a AutomationSettings,
    pub(super) status_prefix: &'a str,
}

pub(in crate::acquisition) fn is_equal_or_ancestor_norm(candidate: &Path, target: &Path) -> bool {
    let c_s = candidate.to_string_lossy().replace('\\', "/");
    let t_s = target.to_string_lossy().replace('\\', "/");
    let c_trim = c_s.trim_end_matches('/');
    let t_trim = t_s.trim_end_matches('/');
    if c_trim.is_empty() {
        return true;
    }
    if cfg!(windows) {
        let cl = c_trim.to_ascii_lowercase();
        let tl = t_trim.to_ascii_lowercase();
        tl == cl || tl.strip_prefix(&cl).is_some_and(|r| r.starts_with('/'))
    } else {
        t_trim == c_trim
            || t_trim
                .strip_prefix(c_trim)
                .is_some_and(|r| r.starts_with('/'))
    }
}

fn validate_cleanup_path_against_protected_roots(
    candidate: &Path,
    root_folder_paths: &[String],
    mapping_local_paths: &[String],
    seed_relocate_paths: &[String],
) -> Result<(), String> {
    for rf in root_folder_paths {
        let trimmed = rf.trim();
        if !trimmed.is_empty()
            && (is_equal_or_ancestor_norm(candidate, Path::new(trimmed))
                || is_equal_or_ancestor_norm(Path::new(trimmed), candidate))
        {
            return Err(format!(
                "Refusing to delete '{}' because it overlaps library root folder '{trimmed}'",
                candidate.display()
            ));
        }
    }
    for mp in mapping_local_paths {
        let trimmed = mp.trim();
        if !trimmed.is_empty() && is_equal_or_ancestor_norm(candidate, Path::new(trimmed)) {
            return Err(format!(
                "Refusing to delete '{}' because it equals or contains remote path mapping root '{trimmed}'",
                candidate.display()
            ));
        }
    }
    for sr in seed_relocate_paths {
        let trimmed = sr.trim();
        if !trimmed.is_empty() && is_equal_or_ancestor_norm(candidate, Path::new(trimmed)) {
            return Err(format!(
                "Refusing to delete '{}' because it equals or contains seed relocate path '{trimmed}'",
                candidate.display()
            ));
        }
    }
    Ok(())
}

/// Safely removes a completed download payload from disk for clients whose remove API does not
/// delete local files (SABnzbd, NZBGet, rTorrent). Refuses symlinks, data_dir overlap,
/// library root folders (ancestors or descendants), remote-path-mapping roots, and
/// `seed_relocate_path` roots (re-checked after `canonicalize`).
pub(super) async fn cleanup_completed_output_path(
    output_path: &Path,
    data_dir: Option<&Path>,
    root_folder_paths: &[String],
    mapping_local_paths: &[String],
    seed_relocate_paths: &[String],
) -> Result<(), String> {
    validate_output_path_safety(output_path, data_dir).map_err(|e| e.to_string())?;
    validate_cleanup_path_against_protected_roots(
        output_path,
        root_folder_paths,
        mapping_local_paths,
        seed_relocate_paths,
    )?;
    let target = output_path.to_path_buf();
    let data_dir_owned = data_dir.map(Path::to_path_buf);
    let roots_owned = root_folder_paths.to_vec();
    let mappings_owned = mapping_local_paths.to_vec();
    let seed_owned = seed_relocate_paths.to_vec();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let meta = match std::fs::symlink_metadata(&target) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("Failed inspecting '{}': {e}", target.display())),
        };
        if meta.file_type().is_symlink() {
            return Err(format!(
                "Refusing to delete symlink '{}'",
                target.display()
            ));
        }
        if let Ok(canon) = std::fs::canonicalize(&target) {
            validate_output_path_safety(&canon, data_dir_owned.as_deref())
                .map_err(|e| e.to_string())?;
            validate_cleanup_path_against_protected_roots(
                &canon,
                &roots_owned,
                &mappings_owned,
                &seed_owned,
            )?;
        }
        if meta.is_dir() {
            std::fs::remove_dir_all(&target)
                .map_err(|e| format!("Failed removing directory '{}': {e}", target.display()))
        } else {
            std::fs::remove_file(&target)
                .map_err(|e| format!("Failed removing file '{}': {e}", target.display()))
        }
    })
    .await
    .map_err(|e| format!("Completed download cleanup task panicked: {e}"))?
}

impl AcquisitionService {
    /// Finalizes a tracked download after all planned files imported successfully.
    ///
    /// Returns `Ok(true)` if the CAS transition from `importing_state` committed.
    pub(super) async fn finalize_imported_tracked_download(
        &self,
        req: FinalizeImportedRequest<'_>,
    ) -> Result<bool, CoreError> {
        let protocol = req
            .td
            .protocol
            .parse::<DownloadProtocol>()
            .unwrap_or(DownloadProtocol::Torrent);
        let client_type = req
            .client_row
            .and_then(|c| c.client_type.parse::<DownloadClientType>().ok());
        let is_local_fs =
            client_type.is_some_and(|ct| client_capabilities(ct).uses_local_filesystem);
        let remove_completed = req.client_row.is_some_and(|c| c.remove_completed);
        let live_status = req
            .live_item
            .map(|i| i.status.to_ascii_lowercase())
            .unwrap_or_default();
        let seeding_done = if is_local_fs {
            true
        } else {
            req.live_item.is_some_and(|live| {
                is_seeding_finished(
                    live,
                    &req.td.release_title,
                    req.seeding_eps,
                    req.auto_cfg,
                    req.indexer_opt,
                )
            })
        };

        let remove_ext_id = req
            .live_item
            .map(|i| i.external_id.as_str())
            .or(req.td.external_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let (event, msg, should_remove_now) = if req.any_already_in_place {
            tracing::info!(
                tracked_download_id = req.td.id,
                external_id = ?remove_ext_id,
                "CDH imported file(s) already in place; skipping client deletion and ImportedSeeding to protect live library files"
            );
            (
                DownloadEvent::ImportSucceededFinal,
                format!(
                    "{} (already in place; skipped client file deletion)",
                    req.status_prefix
                ),
                false,
            )
        } else if protocol == DownloadProtocol::Torrent && remove_completed && !is_local_fs {
            // Stay in ImportedSeeding when the client is temporarily unreachable or seed limits
            // are not yet satisfied (including paused 100% torrents awaiting ratio/time goals).
            let awaiting_seeding = req.live_item.is_none()
                || (!seeding_done
                    && matches!(live_status.as_str(), "seeding" | "completed" | "paused"));
            if awaiting_seeding {
                (
                    DownloadEvent::ImportSucceededSeeding,
                    format!("{}; seeding in torrent client", req.status_prefix),
                    false,
                )
            } else if seeding_done {
                (
                    DownloadEvent::ImportSucceededFinal,
                    format!("{}; seeding goal met", req.status_prefix),
                    true,
                )
            } else {
                (
                    DownloadEvent::ImportSucceededFinal,
                    req.status_prefix.to_string(),
                    false,
                )
            }
        } else {
            (
                DownloadEvent::ImportSucceededFinal,
                req.status_prefix.to_string(),
                remove_completed && (protocol != DownloadProtocol::Torrent || is_local_fs),
            )
        };

        let remove_via_seeding_stage =
            !req.any_already_in_place && protocol == DownloadProtocol::Torrent && !is_local_fs && should_remove_now;
        let (event, msg) = if remove_via_seeding_stage {
            // Transition through ImportedSeeding before calling `adapter.remove()` so a transient
            // removal failure never reverses terminal `Imported`.
            (
                DownloadEvent::ImportSucceededSeeding,
                format!("{}; removing from torrent client", req.status_prefix),
            )
        } else {
            (event, msg)
        };

        let cross_seed_event = build_cross_seed_outbox_event(
            req.td.id,
            protocol,
            remove_ext_id,
            req.output_path,
            req.auto_cfg,
        );

        let Ok(final_state) = req.importing_state.transition(event) else {
            return Ok(false);
        };
        let committed = self
            .transition_simple_with_outbox(
                req.td.id,
                req.importing_state,
                final_state,
                Some(&msg),
                Some(Utc::now()),
                cross_seed_event,
            )
            .await?;
        if !committed {
            return Ok(false);
        }

        if req.any_already_in_place {
            return Ok(true);
        }
        let (Some(client_row), Some(ext_id)) = (req.client_row, remove_ext_id) else {
            return Ok(true);
        };

        let has_sibling = self
            .has_non_terminal_sibling_for_external_id(req.td.id, client_row.id, client_type, ext_id)
            .await
            .unwrap_or(true);

        if !should_remove_now {
            if client_type.is_some_and(|ct| client_capabilities(ct).supports_post_import_category) {
                let mut opts: marquee_domain::DownloadClientOptions =
                    serde_json::from_str(&client_row.options_json).unwrap_or_default();
                opts.normalize();
                if let Some(ref post_cat) = opts.post_import_category {
                    if has_sibling {
                        tracing::info!(
                            tracked_download_id = req.td.id,
                            client_id = client_row.id,
                            client_name = %client_row.name,
                            external_id = %ext_id,
                            category = %post_cat,
                            "CDH skipping post-import category change because another non-terminal tracked download shares the same external_id"
                        );
                    } else {
                        let cat_res = if let Some(adapter) = req.existing_adapter {
                            adapter.set_category(ext_id, post_cat).await
                        } else {
                            match self.build_client_adapter(client_row) {
                                Ok(adapter) => adapter.set_category(ext_id, post_cat).await,
                                Err(err) => Err(anyhow::anyhow!("{err}")),
                            }
                        };
                        if let Err(err) = cat_res {
                            tracing::warn!(
                                tracked_download_id = req.td.id,
                                client_name = %client_row.name,
                                category = %post_cat,
                                error = %redact_secrets_in_text(&err.to_string()),
                                "CDH failed to update post-import download category"
                            );
                        }
                    }
                }
            }
            return Ok(true);
        }

        if has_sibling {
            tracing::info!(
                tracked_download_id = req.td.id,
                client_id = client_row.id,
                client_name = %client_row.name,
                external_id = %ext_id,
                "CDH skipping post-import client removal because another non-terminal tracked download shares the same external_id"
            );
            return Ok(true);
        }

        let (shares_payload, delete_files) =
            if protocol == DownloadProtocol::Torrent && !is_local_fs {
                match req.client_live_items {
                    Some(items) => {
                        let shared = self
                            .client_queue_shares_payload_path(
                                client_row,
                                client_type,
                                ext_id,
                                Some(req.output_path),
                                req.live_item.is_some_and(|i| i.output_path_is_shared_root),
                                items,
                                req.existing_adapter,
                                req.mappings,
                            )
                            .await;
                        (shared, !shared)
                    }
                    None => (false, false),
                }
            } else {
                (false, true)
            };
        if shares_payload {
            tracing::info!(
                tracked_download_id = req.td.id,
                client_id = client_row.id,
                client_name = %client_row.name,
                external_id = %ext_id,
                "CDH removing torrent entry with delete_files=false to preserve shared cross-seed sibling payload"
            );
        } else if protocol == DownloadProtocol::Torrent
            && !is_local_fs
            && req.client_live_items.is_none()
        {
            tracing::info!(
                tracked_download_id = req.td.id,
                client_id = client_row.id,
                client_name = %client_row.name,
                external_id = %ext_id,
                "CDH removing torrent entry with delete_files=false because live client queue snapshot is unavailable"
            );
        }

        let rem_res = if let Some(adapter) = req.existing_adapter {
            adapter.remove(ext_id, delete_files).await
        } else {
            match self.build_client_adapter(client_row) {
                Ok(adapter) => adapter.remove(ext_id, delete_files).await,
                Err(err) => Err(anyhow::anyhow!("{err}")),
            }
        };
        if let Err(err) = rem_res {
            tracing::warn!(
                tracked_download_id = req.td.id,
                client_name = %client_row.name,
                error = %redact_secrets_in_text(&err.to_string()),
                "CDH failed to remove completed download from client after DB commit"
            );
            if remove_via_seeding_stage {
                let _ = self
                    .transition_simple(
                        req.td.id,
                        DownloadState::ImportedSeeding,
                        DownloadState::ImportedSeeding,
                        Some(&format!("{}; client cleanup pending retry", req.status_prefix)),
                        None,
                    )
                    .await;
            }
        } else {
            if delete_files
                && req.allow_local_cleanup
                && !req.read_only_mode
                && !req.any_already_in_place
                && client_type.is_some_and(|ct| !client_capabilities(ct).remove_deletes_completed_files)
            {
                self.cleanup_completed_files_best_effort(req.td.id, req.output_path)
                    .await;
            }
            if remove_via_seeding_stage
                && let Ok(done_state) =
                    DownloadState::ImportedSeeding.transition(DownloadEvent::SeedingCompleted)
            {
                let _ = self
                    .transition_simple(
                        req.td.id,
                        DownloadState::ImportedSeeding,
                        done_state,
                        Some(&format!("{}; seeding goal met", req.status_prefix)),
                        None,
                    )
                    .await;
            }
        }

        Ok(true)
    }

    pub(super) async fn cleanup_completed_files_best_effort(
        &self,
        tracked_download_id: i64,
        output_path: &Path,
    ) {
        let conn = self.db.read().conn();
        let root_paths: Vec<String> = root_folders::Entity::find()
            .all(conn)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|r| r.path)
            .collect();
        let mapping_paths: Vec<String> = remote_path_mappings::Entity::find()
            .all(conn)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|m| m.local_path)
            .collect();
        let seed_relocate_paths: Vec<String> = download_clients::Entity::find()
            .all(conn)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter_map(|c| c.seed_relocate_path)
            .filter(|s| !s.trim().is_empty())
            .collect();
        if let Err(err) = cleanup_completed_output_path(
            output_path,
            self.data_dir.as_deref(),
            &root_paths,
            &mapping_paths,
            &seed_relocate_paths,
        )
        .await
        {
            tracing::warn!(
                tracked_download_id,
                output_path = %output_path.display(),
                error = %err,
                "CDH completed download disk cleanup skipped or failed"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn cleanup_completed_output_path_refuses_roots_mappings_and_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("media");
        let downloads = tmp.path().join("downloads");
        let job_dir = downloads.join("Movie.2025.1080p");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&job_dir).unwrap();
        std::fs::write(job_dir.join("Movie.2025.mkv"), b"video").unwrap();

        let root_str = root.to_string_lossy().to_string();
        let dl_str = downloads.to_string_lossy().to_string();

        // Refuse library root folder, its ancestor, and paths inside it.
        let nested_in_root = root.join("Inception (2010)");
        std::fs::create_dir_all(&nested_in_root).unwrap();
        assert!(
            cleanup_completed_output_path(&root, None, std::slice::from_ref(&root_str), &[], &[])
                .await
                .is_err()
        );
        assert!(
            cleanup_completed_output_path(tmp.path(), None, std::slice::from_ref(&root_str), &[], &[])
                .await
                .is_err()
        );
        assert!(
            cleanup_completed_output_path(
                &nested_in_root,
                None,
                std::slice::from_ref(&root_str),
                &[],
                &[]
            )
            .await
            .is_err()
        );
        assert!(nested_in_root.exists());
        // Refuse remote path mapping root, its ancestor, and seed_relocate_path root.
        let seed_root = tmp.path().join("seeding");
        let seed_str = seed_root.to_string_lossy().to_string();
        assert!(
            cleanup_completed_output_path(
                &downloads,
                None,
                std::slice::from_ref(&root_str),
                std::slice::from_ref(&dl_str),
                &[]
            )
            .await
            .is_err()
        );
        assert!(
            cleanup_completed_output_path(
                tmp.path(),
                None,
                &[],
                std::slice::from_ref(&dl_str),
                &[]
            )
            .await
            .is_err()
        );
        assert!(
            cleanup_completed_output_path(&seed_root, None, &[], &[], std::slice::from_ref(&seed_str))
                .await
                .is_err()
        );
        // Refuse symlink inside downloads.
        let sym = downloads.join("link_job");
        std::os::unix::fs::symlink(&job_dir, &sym).unwrap();
        assert!(
            cleanup_completed_output_path(
                &sym,
                None,
                std::slice::from_ref(&root_str),
                std::slice::from_ref(&dl_str),
                &[]
            )
            .await
            .is_err()
        );
        assert!(job_dir.exists());

        // Valid job subdirectory is deleted cleanly.
        cleanup_completed_output_path(&job_dir, None, &[root_str], &[dl_str], &[seed_str])
            .await
            .unwrap();
        assert!(!job_dir.exists());
    }
}
