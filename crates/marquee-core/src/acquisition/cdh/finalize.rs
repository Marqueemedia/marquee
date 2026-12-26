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
use marquee_db::entities::{download_clients, indexers, tracked_downloads};
use marquee_domain::{DownloadClientType, DownloadEvent, DownloadProtocol, DownloadState, EpisodeId};
use marquee_integrations::downloads::{DownloadClient, QueueItem, client_capabilities};
use marquee_integrations::http::redact_secrets_in_text;

use crate::acquisition::AcquisitionService;
use crate::error::CoreError;
use crate::settings::AutomationSettings;

use super::{build_cross_seed_outbox_event, is_seeding_finished};

pub(super) struct FinalizeImportedRequest<'a> {
    pub(super) td: &'a tracked_downloads::Model,
    pub(super) importing_state: DownloadState,
    pub(super) client_row: Option<&'a download_clients::Model>,
    pub(super) live_item: Option<&'a QueueItem>,
    pub(super) existing_adapter: Option<&'a dyn DownloadClient>,
    pub(super) seeding_eps: &'a [EpisodeId],
    pub(super) indexer_opt: Option<&'a indexers::Model>,
    pub(super) output_path: &'a Path,
    pub(super) any_already_in_place: bool,
    pub(super) auto_cfg: &'a AutomationSettings,
    pub(super) status_prefix: &'a str,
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
                is_seeding_finished(live, req.seeding_eps, req.auto_cfg, req.indexer_opt)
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

        let rem_res = if let Some(adapter) = req.existing_adapter {
            adapter.remove(ext_id, true).await
        } else {
            match self.build_client_adapter(client_row) {
                Ok(adapter) => adapter.remove(ext_id, true).await,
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
        } else if remove_via_seeding_stage
            && let Ok(done_state) = DownloadState::ImportedSeeding.transition(DownloadEvent::SeedingCompleted)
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

        Ok(true)
    }
}
