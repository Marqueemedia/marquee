//! Tracked download lookup and import execution for path-scoped completed download scans.
//!
//! Owns `find_tracked_download_by_external_id` and `import_tracked_from_path_scan`. Does *not*
//! own untracked catalog matching (`path_scan::untracked`).
//! Invariants: includes `"submitting"` in active-state matching before scope checks, bounds
//! live download-client `list_queue()` polls to 15s, and honors seeding safety under `Auto`.

use std::collections::HashMap;
use std::time::Duration as StdDuration;

use marquee_db::entities::{download_clients, indexers, libraries, tracked_downloads, version_targets};
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::{
    DownloadClientType, DownloadEvent, DownloadProtocol, DownloadState, MediaType,
    TrackedDownloadId, VersionTargetId,
};
use marquee_integrations::downloads::QueueItem;
use marquee_integrations::http::redact_urls_in_text;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
use tokio_util::sync::CancellationToken;

use super::super::discovery::{DiscoveredDownloadFiles, ImportPlanOutcome};
use super::super::finalize::FinalizeImportedRequest;
use super::super::{
    CdhCycleSummary, apply_mapped_path, external_ids_match, is_seeding_finished,
    load_tracked_episodes_map,
};
use super::{DownloadedPathScanRequest, resolve_path_scan_import_mode};
use crate::acquisition::AcquisitionService;
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::importer::ImportFileRequest;
use crate::media_fs::TransferOutcome;
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

const CLIENT_QUEUE_TIMEOUT: StdDuration = StdDuration::from_secs(15);

impl AcquisitionService {
    pub(super) async fn find_tracked_download_by_external_id(
        &self,
        ext_id: &str,
    ) -> Result<Option<(tracked_downloads::Model, Option<download_clients::Model>)>, CoreError>
    {
        let needle = ext_id.trim();
        if needle.is_empty() {
            return Ok(None);
        }
        let conn = self.db.read().conn();
        let active_rows = tracked_downloads::Entity::find()
            .filter(tracked_downloads::Column::State.is_in([
                "submitting",
                "queued",
                "downloading",
                "relocating",
                "importing",
                "imported_seeding",
                "imported",
                "needs_manual_import",
            ]))
            .filter(tracked_downloads::Column::ExternalId.is_not_null())
            .order_by_desc(tracked_downloads::Column::Id)
            .all(conn)
            .await?;
        if active_rows.is_empty() {
            return Ok(None);
        }
        let clients_by_id: HashMap<i64, download_clients::Model> =
            download_clients::Entity::find()
                .all(conn)
                .await?
                .into_iter()
                .map(|c| (c.id, c))
                .collect();

        for td in active_rows {
            let Some(ref td_ext) = td.external_id else {
                continue;
            };
            let client_opt = td.client_id.and_then(|cid| clients_by_id.get(&cid).cloned());
            let client_type = client_opt
                .as_ref()
                .and_then(|c| c.client_type.parse::<DownloadClientType>().ok());
            if external_ids_match(client_type, needle, td_ext) {
                return Ok(Some((td, client_opt)));
            }
        }
        Ok(None)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn import_tracked_from_path_scan(
        &self,
        td: tracked_downloads::Model,
        client_row: Option<download_clients::Model>,
        req: &DownloadedPathScanRequest,
        disc: &DiscoveredDownloadFiles,
        media_cfg: &MediaManagementConfig,
        cancel: &CancellationToken,
        mut summary: CdhCycleSummary,
    ) -> Result<CdhCycleSummary, CoreError> {
        let Some(target_id_raw) = td.version_target_id else {
            summary.errors.push(format!(
                "Tracked download {} has no version target attached",
                td.id
            ));
            return Ok(summary);
        };

        let (target_in_scope, td_eps, indexer_opt) = {
            let conn = self.db.read().conn();
            let Some(target) = version_targets::Entity::find_by_id(target_id_raw)
                .one(conn)
                .await?
            else {
                summary.errors.push(format!(
                    "Tracked download {} references missing target {}",
                    td.id, target_id_raw
                ));
                return Ok(summary);
            };
            let Some(lib) = libraries::Entity::find_by_id(target.library_id)
                .one(conn)
                .await?
            else {
                summary.errors.push(format!(
                    "Tracked download {} references missing library {}",
                    td.id, target.library_id
                ));
                return Ok(summary);
            };
            let lib_mt = lib.media_type.parse::<MediaType>().ok();
            let lib_ok = req
                .library_id
                .is_none_or(|req_lib| req_lib.as_i64() == lib.id);
            let mt_ok = req.media_types.is_empty()
                || lib_mt.is_some_and(|mt| req.media_types.contains(&mt));

            let td_eps = load_tracked_episodes_map(conn, std::slice::from_ref(&td))
                .await?
                .remove(&td.id)
                .unwrap_or_default();
            let indexer_opt = match td.indexer_id {
                Some(iid) => indexers::Entity::find_by_id(iid).one(conn).await?,
                None => None,
            };
            (lib_ok && mt_ok, td_eps, indexer_opt)
        };

        if !target_in_scope {
            summary.errors.push(format!(
                "Tracked download {} is outside requested scan scope",
                td.id
            ));
            return Ok(summary);
        }

        let cur_state = td
            .state
            .parse::<DownloadState>()
            .unwrap_or(DownloadState::Queued);
        let start_event = match cur_state {
            DownloadState::Queued | DownloadState::Downloading | DownloadState::Relocating => {
                DownloadEvent::ImportStarted
            }
            DownloadState::NeedsManualImport => DownloadEvent::ManualImportStarted,
            _ => {
                return Ok(summary);
            }
        };
        let Ok(importing_state) = cur_state.transition(start_event) else {
            return Ok(summary);
        };

        let protocol = td
            .protocol
            .parse::<DownloadProtocol>()
            .unwrap_or(DownloadProtocol::Torrent);
        let auto_cfg: AutomationSettings = self
            .config_store
            .get_json(CONFIG_KEY_AUTOMATION)
            .await
            .ok()
            .flatten()
            .map(|(_, v)| v)
            .unwrap_or_default();

        let mappings = self.load_remote_path_rules().await?;
        let client_queue_items: Option<Vec<QueueItem>> = if protocol == DownloadProtocol::Torrent
            && let Some(ref c) = client_row
            && let Some(ref ext_id) = td.external_id
            && let Ok(adapter) = self.build_client_adapter(c)
            && let Ok(Ok(mut items)) =
                tokio::time::timeout(CLIENT_QUEUE_TIMEOUT, adapter.list_queue()).await
        {
            let cid_str = c.id.to_string();
            for it in &mut items {
                apply_mapped_path(&c.base_url, &cid_str, it, &mappings);
            }
            let _ = ext_id;
            Some(items)
        } else {
            None
        };
        let live_item: Option<QueueItem> =
            if let (Some(c), Some(ext_id), Some(items)) = (
                client_row.as_ref(),
                td.external_id.as_deref(),
                client_queue_items.as_ref(),
            ) {
                let client_type = c.client_type.parse::<DownloadClientType>().ok();
                items
                    .iter()
                    .find(|i| external_ids_match(client_type, &i.external_id, ext_id))
                    .cloned()
            } else {
                None
            };

        let seeding_done = live_item.as_ref().is_some_and(|live| {
            is_seeding_finished(
                live,
                &td.release_title,
                &td_eps,
                &auto_cfg,
                indexer_opt.as_ref(),
            )
        });
        let remove_completed = client_row.as_ref().is_some_and(|c| c.remove_completed);
        let client_type = client_row
            .as_ref()
            .and_then(|c| c.client_type.parse::<DownloadClientType>().ok());
        let has_sibling = if protocol == DownloadProtocol::Torrent
            && remove_completed
            && seeding_done
            && let Some(ref c) = client_row
            && let Some(ref ext_id) = td.external_id
        {
            self.has_non_terminal_sibling_for_external_id(td.id, c.id, client_type, ext_id)
                .await
                .unwrap_or(true)
        } else {
            false
        };
        let shares_payload = if protocol == DownloadProtocol::Torrent
            && remove_completed
            && seeding_done
            && !has_sibling
            && let Some(ref c) = client_row
            && let Some(ref ext_id) = td.external_id
        {
            match client_queue_items.as_deref() {
                Some(items) => {
                    self.client_queue_shares_payload_path(
                        c,
                        client_type,
                        ext_id,
                        Some(&req.scan_path),
                        live_item.as_ref().is_some_and(|i| i.output_path_is_shared_root),
                        items,
                        None,
                        &mappings,
                    )
                    .await
                }
                None => true,
            }
        } else {
            false
        };
        let can_move_torrent = remove_completed && seeding_done && !has_sibling && !shares_payload;
        let effective_mode = resolve_path_scan_import_mode(
            req.import_mode,
            Some(protocol),
            can_move_torrent,
            media_cfg,
        );

        if !self
            .transition_simple(
                td.id,
                cur_state,
                importing_state,
                Some("Path-scoped import started"),
                None,
            )
            .await?
        {
            return Ok(summary);
        }

        let import_plan = match self.plan_import_files(&td, disc, &td_eps).await {
            ImportPlanOutcome::Ready(p) => p,
            ImportPlanOutcome::AwaitingArchiveExtraction => {
                let clean = "Season pack contains unextracted archive files (.rar/.zip/.7z); waiting for extraction or manual import".to_string();
                self.mark_needs_manual(td.id, importing_state, &clean, &mut summary)
                    .await?;
                summary.errors.push(clean);
                self.events.publish(DomainEvent::QueueUpdated);
                return Ok(summary);
            }
            ImportPlanOutcome::NeedsManual(reason) => {
                let clean = redact_urls_in_text(&reason);
                self.mark_needs_manual(td.id, importing_state, &clean, &mut summary)
                    .await?;
                summary.errors.push(clean);
                self.events.publish(DomainEvent::QueueUpdated);
                return Ok(summary);
            }
        };

        let is_multi_file = import_plan.len() > 1;
        let target_id = VersionTargetId::new(target_id_raw);
        let mut import_errors = Vec::new();
        let mut imported_count = 0usize;
        let mut any_already_in_place = false;

        for (video_path, file_eps) in import_plan {
            if cancel.is_cancelled() {
                let _ = self
                    .mark_needs_manual(
                        td.id,
                        importing_state,
                        "Path-scoped import cancelled mid-transfer",
                        &mut summary,
                    )
                    .await;
                self.events.publish(DomainEvent::QueueUpdated);
                return Err(CoreError::BadRequest(
                    "Path-scoped CDH scan cancelled".into(),
                ));
            }
            match self
                .importer
                .import_file(ImportFileRequest {
                    source_path: video_path.clone(),
                    version_target_id: target_id,
                    episode_ids: file_eps.clone(),
                    mode: effective_mode,
                    replace_existing: true,
                    tracked_download_id: Some(TrackedDownloadId::new(td.id)),
                    source_title: if is_multi_file {
                        None
                    } else {
                        Some(td.release_title.clone())
                    },
                    protocol: Some(protocol),
                    indexer_name: td.indexer_name.clone(),
                    download_client_name: client_row.as_ref().map(|c| c.name.clone()),
                })
                .await
            {
                Ok(res) => {
                    imported_count += 1;
                    if res.transfer_outcome == TransferOutcome::AlreadyInPlace {
                        any_already_in_place = true;
                    }
                    let claim_keys: Vec<String> = file_eps
                        .iter()
                        .map(|eid| format!("target:{}:ep:{}", target_id.as_i64(), eid.as_i64()))
                        .collect();
                    self.heartbeat_and_release_claims(td.id, importing_state, claim_keys)
                        .await;
                }
                Err(err) => {
                    let name = video_path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("file");
                    import_errors
                        .push(format!("{name}: {}", redact_urls_in_text(&err.to_string())));
                    self.heartbeat_and_release_claims(td.id, importing_state, Vec::new())
                        .await;
                }
            }
        }

        if !import_errors.is_empty() {
            let reason = format!("Path-scoped import failed: {}", import_errors.join("; "));
            self.mark_needs_manual(td.id, importing_state, &reason, &mut summary)
                .await?;
            summary.errors.extend(import_errors);
            self.events.publish(DomainEvent::QueueUpdated);
            return Ok(summary);
        }

        // Never run `remove_dir_all` on a caller-supplied scan directory unless it matches
        // the live download client's exact output path for this tracked download.
        let allow_local_cleanup = live_item
            .as_ref()
            .and_then(|item| {
                item.mapped_output_path
                    .as_deref()
                    .or(item.remote_output_path.as_deref())
            })
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some_and(|live_out| {
                let a = req.scan_path.to_string_lossy().replace('\\', "/");
                let b = live_out.replace('\\', "/");
                a.trim_end_matches('/') == b.trim_end_matches('/')
            });
        if self
            .finalize_imported_tracked_download(FinalizeImportedRequest {
                td: &td,
                importing_state,
                client_row: client_row.as_ref(),
                live_item: live_item.as_ref(),
                existing_adapter: None,
                client_live_items: client_queue_items.as_deref(),
                mappings: &mappings,
                seeding_eps: &td_eps,
                indexer_opt: indexer_opt.as_ref(),
                output_path: &req.scan_path,
                allow_local_cleanup,
                any_already_in_place,
                read_only_mode: media_cfg.read_only_mode,
                auto_cfg: &auto_cfg,
                status_prefix: "Imported via path scan",
            })
            .await?
        {
            summary.imported += imported_count;
        }
        self.events.publish(DomainEvent::QueueUpdated);
        Ok(summary)
    }
}
