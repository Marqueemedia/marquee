//! Completed Download Handling (CDH) poll-cycle orchestrator.
//!
//! Owns `run_cdh_cycle`, coordinating client polling (`polling`), untracked-download adoption
//! (`discovery`), completed-download importing (`import_exec`), and state transitions
//! (`transitions`). Does *not* own manual import (`manual_import`) or queue CRUD (`queue`).
//! Invariant: never holds DB write transactions across download-client HTTP calls or file I/O.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use chrono::{Duration, Utc};
use marquee_db::entities::{download_clients, indexers, tracked_downloads};
use marquee_domain::hygiene::CompiledHygienePolicy;
use marquee_domain::{
    ActivityEventType, DownloadClientType, DownloadEvent, DownloadProtocol, DownloadState,
    VersionTargetId,
};
use marquee_integrations::downloads::{QueueItem, client_capabilities, supports_relocate};
use marquee_integrations::http::redact_secrets_in_text;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
use tokio_util::sync::CancellationToken;

use crate::acquisition::AcquisitionService;
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::media_fs::{load_hygiene_policy, load_media_management_config};
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

use super::hygiene::{
    EarlyHygieneResult, SlowOrStalledReason, classify_slow_or_stalled_with_client_state,
    has_recovered_from_stall_with_client_state,
};
use super::polling::{find_live_item, vanish_grace_seconds};
use super::{
    CdhCycleSummary, is_ready_to_import, is_seeding_finished, load_tracked_episodes_map,
    path_is_within, relocation_moving_ceiling_minutes, relocation_timeout_minutes,
    resolve_relocate_target_for_tracked,
};

impl AcquisitionService {
    pub async fn process_completed_downloads(
        &self,
        cancel: CancellationToken,
    ) -> Result<CdhCycleSummary, CoreError> {
        let _ = self
            .recover_stuck_downloads(Duration::minutes(5), Duration::minutes(15))
            .await?;

        let (clients, active_rows, ep_map, indexers_by_id) = {
            let conn = self.db.read().conn();
            let clients = download_clients::Entity::find()
                .filter(download_clients::Column::Enabled.eq(true))
                .order_by_asc(download_clients::Column::Priority)
                .all(conn)
                .await?;
            let active_rows = tracked_downloads::Entity::find()
                .filter(
                    tracked_downloads::Column::State.is_not_in(["imported", "failed", "removed"]),
                )
                .order_by_asc(tracked_downloads::Column::Id)
                .all(conn)
                .await?;
            let ep_map = load_tracked_episodes_map(conn, &active_rows).await?;
            let indexers_by_id: HashMap<i64, indexers::Model> = indexers::Entity::find()
                .all(conn)
                .await?
                .into_iter()
                .map(|i| (i.id, i))
                .collect();
            (clients, active_rows, ep_map, indexers_by_id)
        };

        let mappings = self.load_remote_path_rules().await?;
        let media_cfg = load_media_management_config(&self.config_store).await?;
        let auto_cfg: AutomationSettings = self
            .config_store
            .get_json(CONFIG_KEY_AUTOMATION)
            .await
            .ok()
            .flatten()
            .map(|(_, v)| v)
            .unwrap_or_default();
        let hygiene = load_hygiene_policy(&self.config_store).await?;
        let compiled_hygiene = CompiledHygienePolicy::compile(&hygiene);

        let mut summary = CdhCycleSummary::default();
        let clients_by_id: HashMap<i64, download_clients::Model> =
            clients.iter().map(|c| (c.id, c.clone())).collect();
        let mut claimed_ext_ids: HashSet<(i64, String)> = active_rows
            .iter()
            // Exclude imported_seeding so Migration 0032 multi-version re-grabs can auto-bind
            // the same torrent while an earlier copy continues seeding.
            .filter(|r| r.state != DownloadState::ImportedSeeding.as_str())
            .filter_map(|r| {
                let cid = r.client_id?;
                r.external_id
                    .as_deref()
                    .filter(|e| !e.trim().is_empty())
                    .map(|e| (cid, e.trim().to_ascii_lowercase()))
            })
            .collect();

        let polled = self
            .poll_enabled_download_clients(&clients, &active_rows, &mappings, &cancel, &mut summary)
            .await?;
        let mut all_torrent_live_items: Vec<QueueItem> = Vec::new();
        for item in polled.live_items.values() {
            if item.protocol == DownloadProtocol::Torrent {
                all_torrent_live_items.push(item.clone());
            }
        }
        let usenet_clients_with_active_speed: HashSet<i64> = polled
            .live_items
            .iter()
            .filter(|(_, item)| {
                item.protocol == DownloadProtocol::Usenet && item.download_speed_bps > 0
            })
            .map(|((cid, _), _)| *cid)
            .collect();

        let mut any_changed = false;
        for td in active_rows {
            if cancel.is_cancelled() {
                return Err(CoreError::BadRequest("CDH cancelled".into()));
            }
            let Some(td_client_id) = td.client_id else {
                continue;
            };
            if !polled
                .polled_clients
                .get(&td_client_id)
                .copied()
                .unwrap_or(false)
            {
                continue;
            }
            let Some(client_row) = clients_by_id.get(&td_client_id) else {
                continue;
            };
            summary.tracked_checked += 1;

            let cur_state = td
                .state
                .parse::<DownloadState>()
                .unwrap_or(DownloadState::Queued);
            if cur_state == DownloadState::Submitting {
                continue;
            }

            let td_eps = ep_map.get(&td.id).map(Vec::as_slice).unwrap_or(&[]);
            let Some(ext_id) = self
                .resolve_tracked_external_id(
                    &td,
                    cur_state,
                    client_row,
                    td_eps,
                    &polled.live_items,
                    &mut claimed_ext_ids,
                    auto_cfg.auto_blocklist_on_failure,
                    &mut summary,
                    &mut any_changed,
                )
                .await?
            else {
                continue;
            };

            let client_type = client_row.client_type.parse::<DownloadClientType>().ok();
            let adapter_opt = polled.adapters_by_client.get(&td_client_id).map(|b| b.as_ref());

            let Some(live) = find_live_item(&polled.live_items, td_client_id, &ext_id, client_type)
            else {
                if polled
                    .unverified_missing_ids
                    .contains(&(td_client_id, ext_id.trim().to_ascii_lowercase()))
                {
                    continue;
                }
                let grace_secs = vanish_grace_seconds(client_type);
                let vanish_grace_elapsed = cur_state == DownloadState::ImportedSeeding
                    || td.grabbed_at.with_timezone(&Utc)
                        <= Utc::now() - Duration::seconds(grace_secs);
                if vanish_grace_elapsed
                    && let Ok(next_state) = cur_state.transition(DownloadEvent::RemovedFromClient)
                    && self
                        .transition_simple(
                            td.id,
                            cur_state,
                            next_state,
                            Some("Removed from client"),
                            None,
                        )
                        .await?
                {
                    any_changed = true;
                    if next_state == DownloadState::Imported {
                        summary.seeding_completed += 1;
                    } else {
                        summary.removed += 1;
                    }
                }
                continue;
            };

            let status = live.status.to_ascii_lowercase();
            let protocol = td
                .protocol
                .parse::<DownloadProtocol>()
                .unwrap_or(DownloadProtocol::Torrent);
            let indexer_opt = td.indexer_id.and_then(|id| indexers_by_id.get(&id));

            // Emit sanitized Time-to-Couch progress for active tracked downloads (zero DB writes).
            if let Some(vt_id) = td.version_target_id
                && matches!(
                    cur_state,
                    DownloadState::Queued
                        | DownloadState::Downloading
                        | DownloadState::Relocating
                        | DownloadState::Importing
                )
            {
                let stage = match (cur_state, status.as_str()) {
                    (DownloadState::Importing | DownloadState::Relocating, _)
                    | (_, "unpacking" | "moving" | "verifying" | "repairing") => "importing",
                    (_, "completed" | "seeding") => "importing",
                    (_, "queued") => "searching",
                    _ => "downloading",
                };
                let ep_opt = (td_eps.len() == 1).then(|| td_eps[0]);
                let pct_clamped = live.progress_pct.clamp(0.0, 100.0);
                self.events.publish(DomainEvent::RequestProgressUpdated {
                    version_target_id: VersionTargetId::new(vt_id),
                    episode_id: ep_opt,
                    stage: stage.to_string(),
                    progress_pct: pct_clamped,
                    eta_secs: live.eta_seconds,
                });
                if let Some(ref mp) = self.mobile_push {
                    let la_stage = match stage {
                        "searching" => marquee_integrations::mobile_push::LiveActivityStage::Queued,
                        "importing" => marquee_integrations::mobile_push::LiveActivityStage::Importing,
                        _ => marquee_integrations::mobile_push::LiveActivityStage::Downloading,
                    };
                    let pct_u8 = pct_clamped.round() as u8;
                    let eta_u32 = live.eta_seconds.and_then(|s| u32::try_from(s.max(0)).ok());
                    if let Err(err) = mp
                        .enqueue_progress_updates(
                            VersionTargetId::new(vt_id),
                            td_eps,
                            la_stage,
                            pct_u8,
                            eta_u32,
                        )
                        .await
                    {
                        tracing::warn!(
                            version_target_id = vt_id,
                            error = %err,
                            "Failed enqueueing Live Activity progress update"
                        );
                    }
                }
            }

            // Handle client-reported failure
            if status == "failed" {
                let msg = live
                    .error_message
                    .clone()
                    .unwrap_or_else(|| "Download failed in client".to_string());
                let exempt = indexer_opt.is_some_and(|i| i.skip_stalled_strikes);
                if protocol == DownloadProtocol::Torrent
                    && cur_state != DownloadState::ImportedSeeding
                    && exempt
                    && live.progress_pct >= 5.0
                    && live
                        .error_message
                        .as_deref()
                        .is_some_and(marquee_integrations::downloads::is_fatal_tracker_error)
                {
                    tracing::warn!(
                        tracked_download_id = td.id,
                        external_id = %ext_id,
                        progress_pct = live.progress_pct,
                        error = %redact_secrets_in_text(&msg),
                        "Skipping auto-eviction for tracker error on skip_stalled_strikes indexer (>= 5% progress) to protect private-tracker H&R standing"
                    );
                    continue;
                }
                if cur_state == DownloadState::ImportedSeeding {
                    if let Ok(next_state) = cur_state.transition(DownloadEvent::SeedingFailed)
                        && self
                            .transition_simple(
                                td.id,
                                cur_state,
                                next_state,
                                Some(&redact_secrets_in_text(&msg)),
                                None,
                            )
                            .await?
                    {
                        any_changed = true;
                    }
                } else if let Ok(next_state) = cur_state.transition(DownloadEvent::DownloadFailed)
                    && self
                        .fail_and_blocklist_tracked(
                            &td,
                            cur_state,
                            client_row,
                            next_state,
                            &redact_secrets_in_text(&msg),
                            ActivityEventType::Failed,
                            auto_cfg.auto_blocklist_on_failure,
                        )
                        .await?
                {
                    any_changed = true;
                    summary.failed += 1;
                    let delete_files = if protocol == DownloadProtocol::Torrent {
                        let out_path = live
                            .mapped_output_path
                            .as_deref()
                            .or(live.remote_output_path.as_deref())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(Path::new);
                        !self
                            .client_queue_shares_payload_path(
                                client_row,
                                client_type,
                                &live.external_id,
                                out_path,
                                live.output_path_is_shared_root,
                                &all_torrent_live_items,
                                adapter_opt,
                                &mappings,
                            )
                            .await
                    } else {
                        true
                    };
                    self.try_remove_failed_from_client(
                        td.id,
                        client_row,
                        &ext_id,
                        &live.external_id,
                        delete_files,
                        media_cfg.read_only_mode,
                        adapter_opt,
                    )
                    .await;
                    self.queue_fallback_search_if_eligible(&td, td_eps, &mut summary).await;
                }
                continue;
            }

            // Early torrent file-list hygiene screening while active (once metadata is available)
            if protocol == DownloadProtocol::Torrent
                && !td.files_checked
                && !live.is_metadata_stalled
                && matches!(cur_state, DownloadState::Queued | DownloadState::Downloading)
                && matches!(
                    self.screen_active_torrent_hygiene(
                        &td,
                        cur_state,
                        client_row,
                        adapter_opt,
                        &ext_id,
                        &live.external_id,
                        live.mapped_output_path
                            .as_deref()
                            .or(live.remote_output_path.as_deref())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(Path::new),
                        live.output_path_is_shared_root,
                        &all_torrent_live_items,
                        &mappings,
                        media_cfg.read_only_mode,
                        auto_cfg.auto_blocklist_on_failure,
                        &compiled_hygiene,
                        &mut summary,
                        &mut any_changed,
                    )
                    .await?,
                    EarlyHygieneResult::BlockedAndRemoved
                )
            {
                self.queue_fallback_search_if_eligible(&td, td_eps, &mut summary).await;
                continue;
            }

            // ImportedSeeding -> completed when seeding goal is met or dead-tracker grace elapses
            if cur_state == DownloadState::ImportedSeeding {
                let out_path_opt = live
                    .mapped_output_path
                    .as_deref()
                    .or(live.remote_output_path.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(Path::new);
                if is_seeding_finished(live, &td.release_title, td_eps, &auto_cfg, indexer_opt) {
                    if client_row.remove_completed && media_cfg.read_only_mode {
                        tracing::warn!(
                            tracked_download_id = td.id,
                            client_name = %client_row.name,
                            "CDH skipping removal of finished seeding torrent because Read-Only Safe Mode is active"
                        );
                        continue;
                    }
                    if client_row.remove_completed {
                        if self
                            .has_non_terminal_sibling_for_external_id(
                                td.id,
                                client_row.id,
                                client_type,
                                &ext_id,
                            )
                            .await?
                        {
                            tracing::info!(
                                tracked_download_id = td.id,
                                client_id = client_row.id,
                                client_name = %client_row.name,
                                external_id = %ext_id,
                                "CDH skipping client removal of finished seeding torrent because another non-terminal tracked download shares the same external_id"
                            );
                        } else if let Some(adapter) = adapter_opt {
                            let shares_payload = self
                                .client_queue_shares_payload_path(
                                    client_row,
                                    client_type,
                                    &live.external_id,
                                    out_path_opt,
                                    live.output_path_is_shared_root,
                                    &all_torrent_live_items,
                                    Some(adapter),
                                    &mappings,
                                )
                                .await;
                            let delete_files = !shares_payload;
                            if shares_payload {
                                tracing::info!(
                                    tracked_download_id = td.id,
                                    client_id = client_row.id,
                                    client_name = %client_row.name,
                                    external_id = %live.external_id,
                                    "CDH removing finished seeding torrent with delete_files=false to preserve shared cross-seed sibling payload"
                                );
                            }
                            if let Err(err) = adapter.remove(&live.external_id, delete_files).await
                            {
                                tracing::warn!(
                                    tracked_download_id = td.id,
                                    client_name = %client_row.name,
                                    error = %redact_secrets_in_text(&err.to_string()),
                                    "CDH failed to remove finished seeding torrent; will retry next cycle"
                                );
                                continue;
                            }
                            if delete_files
                                && client_type.is_some_and(|ct| {
                                    !client_capabilities(ct).remove_deletes_completed_files
                                })
                                && let Some(out_path) = out_path_opt
                            {
                                self.cleanup_completed_files_best_effort(td.id, out_path)
                                    .await;
                            }
                        }
                    }
                    if let Ok(next_state) = cur_state.transition(DownloadEvent::SeedingCompleted)
                        && self
                            .transition_simple(
                                td.id,
                                cur_state,
                                next_state,
                                Some("Seeding completed"),
                                None,
                            )
                            .await?
                    {
                        any_changed = true;
                        summary.seeding_completed += 1;
                    }
                    continue;
                }

                // Path B: Dead-tracker reaper for unregistered / trumped ImportedSeeding torrents.
                let reaper_active = protocol == DownloadProtocol::Torrent
                    && auto_cfg.reap_dead_tracker_seeds
                    && auto_cfg.dead_tracker_grace_mins >= 5
                    && client_row.remove_completed
                    && client_type.is_some_and(|ct| client_capabilities(ct).supports_tracker_error);
                if !reaper_active {
                    if td.fatal_tracker_error_since.is_some() {
                        let _ = self.set_fatal_tracker_error_since(td.id, None).await;
                    }
                    continue;
                }

                if cancel.is_cancelled() {
                    return Err(CoreError::BadRequest("CDH cancelled".into()));
                }
                let tracker_res = if live.fatal_tracker_error.is_some() {
                    Ok(live.fatal_tracker_error.clone())
                } else if ((client_type == Some(DownloadClientType::Qbittorrent)
                    && !live.is_actively_uploading)
                    || client_type == Some(DownloadClientType::Rtorrent))
                    && let Some(adapter) = adapter_opt
                {
                    adapter.tracker_error(&live.external_id).await
                } else {
                    Ok(None)
                };

                let tracker_err = match tracker_res {
                    Ok(Some(msg)) => msg,
                    Ok(None) => {
                        if td.fatal_tracker_error_since.is_some() {
                            let _ = self.set_fatal_tracker_error_since(td.id, None).await;
                        }
                        continue;
                    }
                    Err(err) => {
                        tracing::debug!(
                            tracked_download_id = td.id,
                            client_name = %client_row.name,
                            error = %redact_secrets_in_text(&err.to_string()),
                            "CDH dead-tracker check failed transiently; preserving existing grace timer"
                        );
                        continue;
                    }
                };

                let now_utc = Utc::now();
                let Some(since) = td.fatal_tracker_error_since else {
                    let _ = self
                        .set_fatal_tracker_error_since(td.id, Some(now_utc))
                        .await;
                    continue;
                };
                let grace_secs = i64::from(auto_cfg.dead_tracker_grace_mins).saturating_mul(60);
                if (now_utc - since.with_timezone(&Utc)).num_seconds() < grace_secs {
                    continue;
                }
                if media_cfg.read_only_mode {
                    tracing::warn!(
                        tracked_download_id = td.id,
                        client_name = %client_row.name,
                        "CDH skipping dead-tracker reaping because Read-Only Safe Mode is active"
                    );
                    continue;
                }
                if !self
                    .has_non_terminal_sibling_for_external_id(
                        td.id,
                        client_row.id,
                        client_type,
                        &ext_id,
                    )
                    .await?
                    && let Some(adapter) = adapter_opt
                {
                    let shares_payload = self
                        .client_queue_shares_payload_path(
                            client_row,
                            client_type,
                            &live.external_id,
                            out_path_opt,
                            live.output_path_is_shared_root,
                            &all_torrent_live_items,
                            Some(adapter),
                            &mappings,
                        )
                        .await;
                    let delete_files = !shares_payload;
                    if shares_payload {
                        tracing::info!(
                            tracked_download_id = td.id,
                            client_id = client_row.id,
                            client_name = %client_row.name,
                            external_id = %live.external_id,
                            "CDH reaping dead-tracker torrent with delete_files=false to preserve shared cross-seed sibling payload"
                        );
                    }
                    if let Err(err) = adapter.remove(&live.external_id, delete_files).await {
                        tracing::warn!(
                            tracked_download_id = td.id,
                            client_name = %client_row.name,
                            error = %redact_secrets_in_text(&err.to_string()),
                            "CDH failed to reap dead-tracker torrent; will retry next cycle"
                        );
                        continue;
                    }
                    if delete_files
                        && client_type.is_some_and(|ct| {
                            !client_capabilities(ct).remove_deletes_completed_files
                        })
                        && let Some(out_path) = out_path_opt
                    {
                        self.cleanup_completed_files_best_effort(td.id, out_path)
                            .await;
                    }
                }
                let safe_err = redact_secrets_in_text(&tracker_err);
                let msg = format!("Removed: unregistered/trumped on tracker ({safe_err})");
                if let Ok(next_state) = cur_state.transition(DownloadEvent::SeedingCompleted)
                    && self
                        .transition_simple(td.id, cur_state, next_state, Some(&msg), None)
                        .await?
                {
                    any_changed = true;
                    summary.seeding_completed += 1;
                }
                continue;
            }

            // Relocating state monitoring: wait for client move to finish before importing
            if cur_state == DownloadState::Relocating {
                let reloc_size_bytes = live
                    .size_bytes
                    .max(u64::try_from(td.size_bytes.unwrap_or(0)).unwrap_or(0));
                let reloc_target = if client_type.is_some_and(supports_relocate) {
                    client_row
                        .seed_relocate_path
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|tpl| {
                            resolve_relocate_target_for_tracked(
                                tpl,
                                td.category.as_deref(),
                                live.category.as_deref(),
                                &live.labels,
                            )
                        })
                        .filter(|s| !s.is_empty())
                } else {
                    None
                };
                if status == "moving" {
                    let ceiling_mins = relocation_moving_ceiling_minutes(reloc_size_bytes);
                    if td.updated_at.with_timezone(&Utc)
                        <= Utc::now() - Duration::minutes(ceiling_mins)
                    {
                        let msg = format!(
                            "Torrent relocation to '{}' remained in moving state past {ceiling_mins} minutes (current path: '{}')",
                            reloc_target.as_deref().unwrap_or(""),
                            live.remote_output_path.as_deref().unwrap_or("unknown")
                        );
                        if self.record_import_retry(&td, cur_state, &msg).await? {
                            summary.needs_manual += 1;
                        }
                        any_changed = true;
                    }
                    continue;
                }
                let moved = match (reloc_target.as_deref(), live.remote_output_path.as_deref()) {
                    (Some(target), Some(remote)) => path_is_within(remote, target),
                    (None, _) => true,
                    _ => false,
                };
                if !moved {
                    let timeout_mins = relocation_timeout_minutes(reloc_size_bytes);
                    if td.updated_at.with_timezone(&Utc)
                        <= Utc::now() - Duration::minutes(timeout_mins)
                    {
                        let msg = format!(
                            "Torrent relocation to '{}' did not complete within {timeout_mins} minutes (current path: '{}')",
                            reloc_target.as_deref().unwrap_or(""),
                            live.remote_output_path.as_deref().unwrap_or("unknown")
                        );
                        if self.record_import_retry(&td, cur_state, &msg).await? {
                            summary.needs_manual += 1;
                        }
                        any_changed = true;
                    }
                    continue;
                }
            }

            // Active progress transition Queued -> Downloading, plus fatal tracker & stalled cleanup.
            if matches!(
                status.as_str(),
                "queued"
                    | "downloading"
                    | "stalled"
                    | "verifying"
                    | "repairing"
                    | "unpacking"
                    | "moving"
                    | "paused"
            ) {
                let mut effective_state = cur_state;
                if status != "queued"
                    && cur_state == DownloadState::Queued
                    && let Ok(next_state) = cur_state.transition(DownloadEvent::DownloadStarted)
                    && self
                        .transition_simple(
                            td.id,
                            cur_state,
                            next_state,
                            live.status_detail.as_deref(),
                            None,
                        )
                        .await?
                {
                    effective_state = next_state;
                    any_changed = true;
                }

                let exempt = indexer_opt.is_some_and(|i| i.skip_stalled_strikes);

                let recently_grabbed =
                    td.grabbed_at.with_timezone(&Utc) > Utc::now() - Duration::seconds(60);
                if protocol == DownloadProtocol::Torrent
                    && matches!(
                        effective_state,
                        DownloadState::Queued | DownloadState::Downloading
                    )
                    && live.progress_pct < 100.0
                    && (live.is_metadata_stalled
                        || live.is_stalled
                        || (live.download_speed_bps == 0 && !recently_grabbed))
                    && (!exempt || live.progress_pct < 5.0)
                    && let Some(adapter) = adapter_opt
                    && let Ok(Some(tracker_err)) = adapter.tracker_error(&live.external_id).await
                    && let Ok(next_state) = effective_state.transition(DownloadEvent::DownloadFailed)
                {
                    let safe_err = redact_secrets_in_text(&tracker_err);
                    let msg = format!("Fatal tracker error: {safe_err}");
                    if self
                        .fail_and_blocklist_tracked(
                            &td,
                            effective_state,
                            client_row,
                            next_state,
                            &msg,
                            ActivityEventType::Failed,
                            auto_cfg.auto_blocklist_on_failure,
                        )
                        .await?
                    {
                        any_changed = true;
                        summary.failed += 1;
                        let delete_files = {
                            let out_path = live
                                .mapped_output_path
                                .as_deref()
                                .or(live.remote_output_path.as_deref())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(Path::new);
                            !self
                                .client_queue_shares_payload_path(
                                    client_row,
                                    client_type,
                                    &live.external_id,
                                    out_path,
                                    live.output_path_is_shared_root,
                                    &all_torrent_live_items,
                                    Some(adapter),
                                    &mappings,
                                )
                                .await
                        };
                        self.try_remove_failed_from_client(
                            td.id,
                            client_row,
                            &ext_id,
                            &live.external_id,
                            delete_files,
                            media_cfg.read_only_mode,
                            Some(adapter),
                        )
                        .await;
                        self.queue_fallback_search_if_eligible(&td, td_eps, &mut summary).await;
                    }
                    continue;
                }

                let client_has_active_usenet_speed =
                    usenet_clients_with_active_speed.contains(&td_client_id);
                if auto_cfg.stalled_cleanup_enabled
                    && matches!(
                        effective_state,
                        DownloadState::Queued | DownloadState::Downloading
                    )
                {
                    if exempt {
                        if td.stalled_since.is_some() {
                            let _ = self.set_stalled_since(td.id, None).await;
                        }
                    } else if let Some(reason) = classify_slow_or_stalled_with_client_state(
                        &status,
                        live,
                        &auto_cfg,
                        client_has_active_usenet_speed,
                    ) {
                        let now_utc = Utc::now();
                        if let Some(since) = td.stalled_since {
                            let elapsed_mins =
                                (now_utc - since.with_timezone(&Utc)).num_minutes();
                            let threshold_mins = match reason {
                                SlowOrStalledReason::MetadataStuck => {
                                    i64::from(auto_cfg.max_metadata_mins.max(1))
                                }
                                SlowOrStalledReason::StalledZeroSpeed
                                | SlowOrStalledReason::SlowSpeed
                                | SlowOrStalledReason::ExcessiveEta => {
                                    i64::from(auto_cfg.max_stalled_mins.max(1))
                                }
                            };
                            if elapsed_mins >= threshold_mins
                                && let Ok(next_state) =
                                    effective_state.transition(DownloadEvent::DownloadFailed)
                            {
                                let msg = match reason {
                                    SlowOrStalledReason::MetadataStuck => format!(
                                        "Stuck fetching torrent metadata for {elapsed_mins}m (limit {}m)",
                                        auto_cfg.max_metadata_mins.max(1)
                                    ),
                                    SlowOrStalledReason::StalledZeroSpeed => format!(
                                        "Download stalled with 0 B/s for {elapsed_mins}m (limit {}m)",
                                        auto_cfg.max_stalled_mins.max(1)
                                    ),
                                    SlowOrStalledReason::SlowSpeed => format!(
                                        "Download speed ({} KB/s) stayed below {} KB/s for {elapsed_mins}m (limit {}m)",
                                        live.download_speed_bps / 1024,
                                        auto_cfg.min_download_speed_kbps,
                                        auto_cfg.max_stalled_mins.max(1)
                                    ),
                                    SlowOrStalledReason::ExcessiveEta => format!(
                                        "Download ETA ({}h) exceeded {}h ceiling for {elapsed_mins}m (limit {}m)",
                                        live.eta_seconds.unwrap_or(0) / 3600,
                                        auto_cfg.max_download_eta_hours,
                                        auto_cfg.max_stalled_mins.max(1)
                                    ),
                                };
                                if self
                                    .fail_and_blocklist_tracked(
                                        &td,
                                        effective_state,
                                        client_row,
                                        next_state,
                                        &msg,
                                        ActivityEventType::Failed,
                                        auto_cfg.auto_blocklist_on_failure,
                                    )
                                    .await?
                                {
                                    any_changed = true;
                                    summary.failed += 1;
                                    let delete_files = if protocol == DownloadProtocol::Torrent {
                                        let out_path = live
                                            .mapped_output_path
                                            .as_deref()
                                            .or(live.remote_output_path.as_deref())
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty())
                                            .map(Path::new);
                                        !self
                                            .client_queue_shares_payload_path(
                                                client_row,
                                                client_type,
                                                &live.external_id,
                                                out_path,
                                                live.output_path_is_shared_root,
                                                &all_torrent_live_items,
                                                adapter_opt,
                                                &mappings,
                                            )
                                            .await
                                    } else {
                                        true
                                    };
                                    self.try_remove_failed_from_client(
                                        td.id,
                                        client_row,
                                        &ext_id,
                                        &live.external_id,
                                        delete_files,
                                        media_cfg.read_only_mode,
                                        adapter_opt,
                                    )
                                    .await;
                                    self.queue_fallback_search_if_eligible(&td, td_eps, &mut summary).await;
                                }
                            }
                        } else {
                            let _ = self.set_stalled_since(td.id, Some(now_utc)).await;
                        }
                    } else if td.stalled_since.is_some()
                        && has_recovered_from_stall_with_client_state(
                            &status,
                            live,
                            &auto_cfg,
                            client_has_active_usenet_speed,
                        )
                    {
                        let _ = self.set_stalled_since(td.id, None).await;
                    }
                } else if td.stalled_since.is_some() {
                    let _ = self.set_stalled_since(td.id, None).await;
                }
                continue;
            }

            // Completed / Seeding (at 100%) -> optional pre-import relocate, then Import pipeline
            if is_ready_to_import(protocol, &status, live.progress_pct)
                && matches!(
                    cur_state,
                    DownloadState::Queued | DownloadState::Downloading | DownloadState::Relocating
                )
            {
                self.import_completed_tracked_download(
                    &td,
                    cur_state,
                    client_row,
                    client_type,
                    adapter_opt,
                    &all_torrent_live_items,
                    &mappings,
                    &ext_id,
                    live,
                    protocol,
                    td_eps,
                    indexer_opt,
                    &media_cfg,
                    &auto_cfg,
                    &compiled_hygiene,
                    &mut summary,
                    &mut any_changed,
                )
                .await?;
            }
        }

        if any_changed {
            self.events.publish(DomainEvent::QueueUpdated);
        }

        Ok(summary)
    }
}
