use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use chrono::{Duration, Utc};
use marquee_db::entities::{
    active_download_claims, activity_history, download_blocklist, download_clients, episodes,
    indexers, tracked_downloads,
};
use marquee_domain::hygiene::{CompiledHygienePolicy, HygieneVerdict};
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::{
    ActivityEventType, DownloadClientType, DownloadEvent, DownloadProtocol, DownloadState,
    EpisodeId, MediaItemId, TrackedDownloadId, VersionTargetId,
};
use marquee_integrations::downloads::{QueueItem, RemotePathMappingRule, is_blackhole};
use marquee_integrations::http::redact_urls_in_text;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::acquisition::AcquisitionService;
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::importer::{ImportFileRequest, ImportMode};
use crate::media_fs::{
    OUTBOX_TOPIC_CROSS_SEED_WEBHOOK, TransferOutcome, load_hygiene_policy,
    load_media_management_config,
};
use crate::outbox::{OutboxDispatcher, OutboxEventInput};
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

use super::discovery::discover_output_files;
use super::{
    CdhCycleSummary, apply_mapped_path, category_matches, has_active_unpack_markers,
    is_ready_to_import, is_seeding_finished, load_tracked_episodes_map, normalize_match_title,
    path_is_within,
};

struct PolledQueues {
    polled_clients: HashMap<i64, bool>,
    live_items: HashMap<(i64, String), QueueItem>,
}

enum EarlyHygieneResult {
    Continue,
    BlockedAndRemoved,
}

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
            .filter_map(|r| {
                let cid = r.client_id?;
                r.external_id
                    .as_deref()
                    .filter(|e| !e.trim().is_empty())
                    .map(|e| (cid, e.trim().to_ascii_lowercase()))
            })
            .collect();

        let polled = self
            .poll_enabled_download_clients(&clients, &mappings, &cancel, &mut summary)
            .await?;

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

            let Some(ext_id) = self
                .resolve_tracked_external_id(
                    &td,
                    cur_state,
                    client_row,
                    &polled.live_items,
                    &mut claimed_ext_ids,
                    &mut summary,
                    &mut any_changed,
                )
                .await?
            else {
                continue;
            };

            let Some(live) = polled
                .live_items
                .get(&(td_client_id, ext_id.to_ascii_lowercase()))
            else {
                // ImportedSeeding torrents that disappear from a healthy client are done seeding.
                // For active downloads, wait 300s after grabbed_at before marking Removed so
                // asynchronous torrent additions (e.g. qBittorrent/rTorrent) have time to appear.
                let vanish_grace_elapsed = cur_state == DownloadState::ImportedSeeding
                    || td.grabbed_at.with_timezone(&Utc) <= Utc::now() - Duration::seconds(300);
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
            let td_eps = ep_map.get(&td.id).map(Vec::as_slice).unwrap_or(&[]);
            let indexer_opt = td.indexer_id.and_then(|id| indexers_by_id.get(&id));
            let client_type = client_row.client_type.parse::<DownloadClientType>().ok();

            // Handle client-reported failure
            if status == "failed" {
                let msg = live
                    .error_message
                    .clone()
                    .unwrap_or_else(|| "Download failed in client".to_string());
                if cur_state == DownloadState::ImportedSeeding {
                    // Release is already imported; finalize without blocklisting so the row never wedges.
                    if let Ok(next_state) = cur_state.transition(DownloadEvent::SeedingFailed)
                        && self
                            .transition_simple(
                                td.id,
                                cur_state,
                                next_state,
                                Some(&redact_urls_in_text(&msg)),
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
                            &redact_urls_in_text(&msg),
                            ActivityEventType::Failed,
                        )
                        .await?
                {
                    any_changed = true;
                    summary.failed += 1;
                    if !media_cfg.read_only_mode
                        && client_row.remove_failed
                        && !self
                            .has_non_terminal_sibling_for_external_id(
                                td.id,
                                client_row.id,
                                &ext_id,
                            )
                            .await
                            .unwrap_or(true)
                        && let Ok(adapter) = self.build_client_adapter(client_row)
                    {
                        let _ = adapter.remove(&ext_id, true).await;
                    }
                    self.try_trigger_fallback_search(&td, td_eps).await;
                }
                continue;
            }

            // Early torrent file-list hygiene screening while active (once metadata is available)
            if protocol == DownloadProtocol::Torrent
                && !td.files_checked
                && !live.is_metadata_stalled
                && cur_state.holds_active_claim()
                && matches!(
                    self.screen_active_torrent_hygiene(
                        &td,
                        cur_state,
                        client_row,
                        &ext_id,
                        media_cfg.read_only_mode,
                        &compiled_hygiene,
                        &mut summary,
                        &mut any_changed,
                    )
                    .await?,
                    EarlyHygieneResult::BlockedAndRemoved
                )
            {
                self.try_trigger_fallback_search(&td, td_eps).await;
                continue;
            }

            // ImportedSeeding -> completed when seeding goal is met (client completed, ratio, or seed time)
            if cur_state == DownloadState::ImportedSeeding {
                if is_seeding_finished(live, td_eps, &auto_cfg, indexer_opt) {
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
                        } else if let Ok(adapter) = self.build_client_adapter(client_row)
                            && let Err(err) = adapter.remove(&ext_id, true).await
                        {
                            tracing::warn!(
                                tracked_download_id = td.id,
                                client_name = %client_row.name,
                                error = %redact_urls_in_text(&err.to_string()),
                                "CDH failed to remove finished seeding torrent; will retry next cycle"
                            );
                            continue;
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
                }
                continue;
            }

            // Relocating state monitoring: wait for client move to finish before importing
            if cur_state == DownloadState::Relocating {
                if status == "moving" {
                    continue;
                }
                let reloc_target = if client_type.is_some_and(is_blackhole) {
                    None
                } else {
                    client_row
                        .seed_relocate_path
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                };
                let moved = match (reloc_target, live.remote_output_path.as_deref()) {
                    (Some(target), Some(remote)) => path_is_within(remote, target),
                    (None, _) => true,
                    _ => false,
                };
                if !moved {
                    if td.updated_at.with_timezone(&Utc) <= Utc::now() - Duration::minutes(10) {
                        let msg = format!(
                            "Torrent relocation to '{}' did not complete within 10 minutes (current path: '{}')",
                            reloc_target.unwrap_or(""),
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

            // Active progress transition Queued -> Downloading or Relocating, plus stalled cleanup
            if matches!(
                status.as_str(),
                "queued" | "downloading" | "verifying" | "repairing" | "unpacking" | "paused"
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

                if auto_cfg.stalled_cleanup_enabled
                    && matches!(
                        effective_state,
                        DownloadState::Queued | DownloadState::Downloading
                    )
                {
                    let exempt = indexer_opt.is_some_and(|i| i.skip_stalled_strikes);
                    if exempt {
                        if td.stalled_since.is_some() {
                            let _ = self.set_stalled_since(td.id, None).await;
                        }
                    } else {
                        let is_meta_stuck = live.is_metadata_stalled;
                        let is_dl_stalled = !is_meta_stuck
                            && live.progress_pct < 100.0
                            && live.download_speed_bps == 0
                            && (live.is_stalled
                                || (status == "queued" && live.seeder_count == Some(0)));
                        if is_meta_stuck || is_dl_stalled {
                            let now_utc = Utc::now();
                            if let Some(since) = td.stalled_since {
                                let elapsed_mins =
                                    (now_utc - since.with_timezone(&Utc)).num_minutes();
                                let threshold_mins = if is_meta_stuck {
                                    i64::from(auto_cfg.max_metadata_mins.max(1))
                                } else {
                                    i64::from(auto_cfg.max_stalled_mins.max(1))
                                };
                                if elapsed_mins >= threshold_mins
                                    && let Ok(next_state) =
                                        effective_state.transition(DownloadEvent::DownloadFailed)
                                {
                                    let msg = if is_meta_stuck {
                                        format!(
                                            "Stuck fetching torrent metadata for {elapsed_mins}m (limit {}m)",
                                            auto_cfg.max_metadata_mins.max(1)
                                        )
                                    } else {
                                        format!(
                                            "Download stalled with 0 B/s for {elapsed_mins}m (limit {}m)",
                                            auto_cfg.max_stalled_mins.max(1)
                                        )
                                    };
                                    if self
                                        .fail_and_blocklist_tracked(
                                            &td,
                                            effective_state,
                                            client_row,
                                            next_state,
                                            &msg,
                                            ActivityEventType::Failed,
                                        )
                                        .await?
                                    {
                                        any_changed = true;
                                        summary.failed += 1;
                                        if !media_cfg.read_only_mode
                                            && !self
                                                .has_non_terminal_sibling_for_external_id(
                                                    td.id,
                                                    client_row.id,
                                                    &ext_id,
                                                )
                                                .await
                                                .unwrap_or(true)
                                            && let Ok(adapter) = self.build_client_adapter(client_row)
                                        {
                                            let _ = adapter.remove(&ext_id, true).await;
                                        }
                                        self.try_trigger_fallback_search(&td, td_eps).await;
                                    }
                                }
                            } else {
                                let _ = self.set_stalled_since(td.id, Some(now_utc)).await;
                            }
                        } else if td.stalled_since.is_some() {
                            let _ = self.set_stalled_since(td.id, None).await;
                        }
                    }
                } else if td.stalled_since.is_some() {
                    let _ = self.set_stalled_since(td.id, None).await;
                }
                continue;
            }
            if status == "moving" {
                if let Ok(next_state) = cur_state.transition(DownloadEvent::RelocationStarted)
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
                    any_changed = true;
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
                    &ext_id,
                    live,
                    &status,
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

    async fn poll_enabled_download_clients(
        &self,
        clients: &[download_clients::Model],
        mappings: &[RemotePathMappingRule],
        cancel: &CancellationToken,
        summary: &mut CdhCycleSummary,
    ) -> Result<PolledQueues, CoreError> {
        let mut polled_clients: HashMap<i64, bool> = HashMap::new();
        let mut live_items: HashMap<(i64, String), QueueItem> = HashMap::new();

        for c in clients {
            if cancel.is_cancelled() {
                return Err(CoreError::BadRequest("CDH cancelled".into()));
            }
            let adapter = match self.build_client_adapter(c) {
                Ok(a) => a,
                Err(e) => {
                    tracing::warn!(
                        client_id = c.id,
                        client_name = %c.name,
                        error = %redact_urls_in_text(&e.to_string()),
                        "CDH failed to initialize download client adapter"
                    );
                    summary.errors.push(format!("{}: {}", c.name, e));
                    continue;
                }
            };
            let now = Utc::now().fixed_offset();
            match adapter.list_queue().await {
                Ok(mut items) => {
                    summary.clients_polled += 1;
                    polled_clients.insert(c.id, true);
                    let cid_str = c.id.to_string();
                    for mut item in items.drain(..) {
                        apply_mapped_path(&c.base_url, &cid_str, &mut item, mappings);
                        live_items.insert((c.id, item.external_id.to_ascii_lowercase()), item);
                    }
                    self.record_client_poll_status(c.id, None, now).await;
                }
                Err(err) => {
                    let msg = redact_urls_in_text(&err.to_string());
                    tracing::warn!(
                        client_id = c.id,
                        client_name = %c.name,
                        error = %msg,
                        "CDH failed to poll download client queue"
                    );
                    summary.errors.push(format!("{}: {}", c.name, msg));
                    self.record_client_poll_status(c.id, Some(msg), now).await;
                }
            }
        }

        Ok(PolledQueues {
            polled_clients,
            live_items,
        })
    }

    async fn record_client_poll_status(
        &self,
        client_id: i64,
        last_error: Option<String>,
        now: chrono::DateTime<chrono::FixedOffset>,
    ) {
        let _ = self
            .db
            .write_tx(|tx| {
                let last_error = last_error.clone();
                Box::pin(async move {
                    if let Some(row) = download_clients::Entity::find_by_id(client_id)
                        .one(tx)
                        .await?
                    {
                        let mut active: download_clients::ActiveModel = row.into();
                        active.last_error = Set(last_error);
                        active.last_checked_at = Set(Some(now));
                        active.update(tx).await?;
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn resolve_tracked_external_id(
        &self,
        td: &tracked_downloads::Model,
        cur_state: DownloadState,
        client_row: &download_clients::Model,
        live_items: &HashMap<(i64, String), QueueItem>,
        claimed_ext_ids: &mut HashSet<(i64, String)>,
        summary: &mut CdhCycleSummary,
        any_changed: &mut bool,
    ) -> Result<Option<String>, CoreError> {
        if let Some(e) = td.external_id.as_deref()
            && !e.trim().is_empty()
        {
            return Ok(Some(e.trim().to_string()));
        }

        let td_client_id = client_row.id;
        let want_title = normalize_match_title(&td.release_title);
        let candidates: Vec<&QueueItem> = live_items
            .values()
            .filter(|item| {
                !claimed_ext_ids.contains(&(td_client_id, item.external_id.to_ascii_lowercase()))
                    && normalize_match_title(&item.title) == want_title
                    && category_matches(
                        td.category.as_deref(),
                        item.category.as_deref(),
                        &item.labels,
                    )
            })
            .collect();

        if candidates.len() == 1 {
            let matched_ext = candidates[0].external_id.trim().to_string();
            let td_id = td.id;
            let ext_store = matched_ext.clone();
            let now_fix = Utc::now().fixed_offset();
            let saved = self
                .db
                .write_tx(|tx| {
                    let ext_store = ext_store.clone();
                    Box::pin(async move {
                        let res = tracked_downloads::Entity::update_many()
                            .col_expr(
                                tracked_downloads::Column::ExternalId,
                                sea_orm::sea_query::Expr::value(Some(ext_store)),
                            )
                            .col_expr(
                                tracked_downloads::Column::UpdatedAt,
                                sea_orm::sea_query::Expr::value(now_fix),
                            )
                            .filter(tracked_downloads::Column::Id.eq(td_id))
                            .filter(tracked_downloads::Column::ExternalId.is_null())
                            .exec(tx)
                            .await?;
                        Ok::<_, CoreError>(res.rows_affected == 1)
                    })
                })
                .await?;
            if saved {
                claimed_ext_ids.insert((td_client_id, matched_ext.to_ascii_lowercase()));
                *any_changed = true;
                return Ok(Some(matched_ext));
            }
            return Ok(None);
        }

        if td.grabbed_at.with_timezone(&Utc) <= Utc::now() - Duration::minutes(10)
            && let Ok(next_state) = cur_state.transition(DownloadEvent::DownloadFailed)
        {
            let _ = self
                .fail_and_blocklist_tracked(
                    td,
                    cur_state,
                    client_row,
                    next_state,
                    "Tracked download has no external_id and could not be matched in client after 10 minutes",
                    ActivityEventType::Failed,
                )
                .await?;
            *any_changed = true;
            summary.failed += 1;
        }
        Ok(None)
    }

    #[allow(clippy::too_many_arguments)]
    async fn screen_active_torrent_hygiene(
        &self,
        td: &tracked_downloads::Model,
        cur_state: DownloadState,
        client_row: &download_clients::Model,
        ext_id: &str,
        read_only_mode: bool,
        compiled_hygiene: &CompiledHygienePolicy,
        summary: &mut CdhCycleSummary,
        any_changed: &mut bool,
    ) -> Result<EarlyHygieneResult, CoreError> {
        let Ok(adapter) = self.build_client_adapter(client_row) else {
            return Ok(EarlyHygieneResult::Continue);
        };
        let Ok(entries) = adapter.list_files(ext_id).await else {
            return Ok(EarlyHygieneResult::Continue);
        };
        if entries.is_empty() {
            return Ok(EarlyHygieneResult::Continue);
        }

        let paths: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
        match compiled_hygiene.inspect(&paths) {
            HygieneVerdict::Clean | HygieneVerdict::PackedArchiveOnly => {
                let td_id = td.id;
                let _ = self
                    .db
                    .write_tx(|tx| {
                        Box::pin(async move {
                            tracked_downloads::Entity::update_many()
                                .col_expr(
                                    tracked_downloads::Column::FilesChecked,
                                    sea_orm::sea_query::Expr::value(true),
                                )
                                .filter(tracked_downloads::Column::Id.eq(td_id))
                                .filter(tracked_downloads::Column::FilesChecked.eq(false))
                                .exec(tx)
                                .await?;
                            Ok::<_, CoreError>(())
                        })
                    })
                    .await;
                Ok(EarlyHygieneResult::Continue)
            }
            HygieneVerdict::Blocked {
                reason,
                offending_file,
            } => {
                if let Ok(next_state) = cur_state.transition(DownloadEvent::DownloadFailed) {
                    let msg =
                        format!("Blocked by download hygiene policy: {reason} ({offending_file})");
                    if self
                        .fail_and_blocklist_tracked(
                            td,
                            cur_state,
                            client_row,
                            next_state,
                            &msg,
                            ActivityEventType::ImportFailed,
                        )
                        .await?
                    {
                        *any_changed = true;
                        summary.failed += 1;
                        if !read_only_mode
                            && client_row.remove_failed
                            && !self
                                .has_non_terminal_sibling_for_external_id(
                                    td.id,
                                    client_row.id,
                                    ext_id,
                                )
                                .await
                                .unwrap_or(true)
                            && let Ok(adapter) = self.build_client_adapter(client_row)
                        {
                            let _ = adapter.remove(ext_id, true).await;
                        }
                        return Ok(EarlyHygieneResult::BlockedAndRemoved);
                    }
                }
                Ok(EarlyHygieneResult::Continue)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn import_completed_tracked_download(
        &self,
        td: &tracked_downloads::Model,
        cur_state: DownloadState,
        client_row: &download_clients::Model,
        client_type: Option<DownloadClientType>,
        ext_id: &str,
        live: &QueueItem,
        status: &str,
        protocol: DownloadProtocol,
        td_eps: &[EpisodeId],
        indexer_opt: Option<&indexers::Model>,
        media_cfg: &MediaManagementConfig,
        auto_cfg: &AutomationSettings,
        compiled_hygiene: &CompiledHygienePolicy,
        summary: &mut CdhCycleSummary,
        any_changed: &mut bool,
    ) -> Result<(), CoreError> {
        if media_cfg.read_only_mode {
            tracing::warn!(
                tracked_download_id = td.id,
                release_title = %td.release_title,
                "CDH skipping completed download import because Read-Only Safe Mode is active"
            );
            return Ok(());
        }

        // Opt-in pre-import torrent relocation (non-Blackhole torrent clients only)
        if cur_state != DownloadState::Relocating
            && protocol == DownloadProtocol::Torrent
            && !client_type.is_some_and(is_blackhole)
            && let Some(reloc_path) = client_row
                .seed_relocate_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            let already_relocated = live
                .remote_output_path
                .as_deref()
                .is_some_and(|r| path_is_within(r, reloc_path));
            if !already_relocated {
                match self.build_client_adapter(client_row) {
                    Ok(adapter) => match adapter.relocate(ext_id, reloc_path).await {
                        Ok(()) => {
                            if let Ok(next_state) =
                                cur_state.transition(DownloadEvent::RelocationStarted)
                                && self
                                    .transition_simple(
                                        td.id,
                                        cur_state,
                                        next_state,
                                        Some(&format!(
                                            "Relocating torrent to '{reloc_path}' before import"
                                        )),
                                        None,
                                    )
                                    .await?
                            {
                                *any_changed = true;
                            }
                        }
                        Err(err) => {
                            let msg = format!(
                                "Failed to relocate completed torrent to '{reloc_path}': {}",
                                redact_urls_in_text(&err.to_string())
                            );
                            tracing::warn!(
                                tracked_download_id = td.id,
                                error = %msg,
                                "CDH failed to relocate completed torrent"
                            );
                            if self.record_import_retry(td, cur_state, &msg).await? {
                                summary.needs_manual += 1;
                            }
                            *any_changed = true;
                        }
                    },
                    Err(err) => {
                        tracing::warn!(
                            tracked_download_id = td.id,
                            error = %redact_urls_in_text(&err.to_string()),
                            "CDH failed to build client adapter for relocation"
                        );
                    }
                }
                return Ok(());
            }
        }

        let mapped_path = live
            .mapped_output_path
            .as_deref()
            .or(live.remote_output_path.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let Some(output_path) = mapped_path else {
            tracing::warn!(
                tracked_download_id = td.id,
                release_title = %td.release_title,
                client_name = %client_row.name,
                "CDH download completed without an output path"
            );
            if self
                .record_import_retry(td, cur_state, "Download completed without an output path")
                .await?
            {
                summary.needs_manual += 1;
            }
            *any_changed = true;
            return Ok(());
        };

        let Some(target_id) = td.version_target_id.map(VersionTargetId::new) else {
            tracing::warn!(
                tracked_download_id = td.id,
                release_title = %td.release_title,
                "CDH moving download to NeedsManualImport: no version target attached"
            );
            if let Ok(importing_state) = cur_state.transition(DownloadEvent::ImportStarted)
                && self
                    .transition_simple(td.id, cur_state, importing_state, Some("Importing"), None)
                    .await?
            {
                self.mark_needs_manual(
                    td.id,
                    importing_state,
                    "No version target attached to tracked download",
                    summary,
                )
                .await?;
                *any_changed = true;
            }
            return Ok(());
        };

        // Guard against active unpacking / partial writes (.part / .!qB / _UNPACK_)
        let unpack_check_path = output_path.clone();
        let unpacking =
            tokio::task::spawn_blocking(move || has_active_unpack_markers(&unpack_check_path))
                .await
                .unwrap_or(false);
        if unpacking {
            if self
                .record_import_retry(
                    td,
                    cur_state,
                    "Download still unpacking or writing partial files (.part / .!qB / _UNPACK_)",
                )
                .await?
            {
                summary.needs_manual += 1;
            }
            *any_changed = true;
            return Ok(());
        }

        let disc = match discover_output_files(output_path.clone()).await {
            Ok(d) => d,
            Err(e @ CoreError::NotFound(_)) => {
                let reason = format!(
                    "Output path inaccessible: {}",
                    redact_urls_in_text(&e.to_string())
                );
                tracing::warn!(
                    tracked_download_id = td.id,
                    release_title = %td.release_title,
                    output_path = %output_path.display(),
                    remote_output_path = ?live.remote_output_path,
                    mapped_output_path = ?live.mapped_output_path,
                    error = %reason,
                    "CDH output path temporarily inaccessible (check PUID/PGID permissions and Remote Path Mappings)"
                );
                if self.record_import_retry(td, cur_state, &reason).await? {
                    summary.needs_manual += 1;
                }
                *any_changed = true;
                return Ok(());
            }
            Err(e) => {
                let reason = format!(
                    "Output path inaccessible: {}",
                    redact_urls_in_text(&e.to_string())
                );
                tracing::warn!(
                    tracked_download_id = td.id,
                    release_title = %td.release_title,
                    output_path = %output_path.display(),
                    error = %reason,
                    "CDH moving download to NeedsManualImport: invalid output path"
                );
                if let Ok(importing_state) = cur_state.transition(DownloadEvent::ImportStarted)
                    && self
                        .transition_simple(
                            td.id,
                            cur_state,
                            importing_state,
                            Some("Importing"),
                            None,
                        )
                        .await?
                {
                    self.mark_needs_manual(td.id, importing_state, &reason, summary)
                        .await?;
                    *any_changed = true;
                }
                return Ok(());
            }
        };

        let Ok(importing_state) = cur_state.transition(DownloadEvent::ImportStarted) else {
            return Ok(());
        };
        if !self
            .transition_simple(td.id, cur_state, importing_state, Some("Importing"), None)
            .await?
        {
            return Ok(());
        }
        *any_changed = true;

        let all_str: Vec<String> = disc
            .all_paths
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        let all_refs: Vec<&str> = all_str.iter().map(String::as_str).collect();
        match compiled_hygiene.inspect(&all_refs) {
            HygieneVerdict::Clean => {}
            HygieneVerdict::PackedArchiveOnly => {
                self.mark_needs_manual(
                    td.id,
                    importing_state,
                    "Download contains packed archives awaiting extraction",
                    summary,
                )
                .await?;
                return Ok(());
            }
            HygieneVerdict::Blocked {
                reason,
                offending_file,
            } => {
                let failed = importing_state
                    .transition(DownloadEvent::DownloadFailed)
                    .unwrap_or(DownloadState::Failed);
                let msg =
                    format!("Blocked by download hygiene policy: {reason} ({offending_file})");
                let _ = self
                    .fail_and_blocklist_tracked(
                        td,
                        importing_state,
                        client_row,
                        failed,
                        &msg,
                        ActivityEventType::ImportFailed,
                    )
                    .await?;
                summary.failed += 1;
                if client_row.remove_failed
                    && !self
                        .has_non_terminal_sibling_for_external_id(td.id, client_row.id, ext_id)
                        .await
                        .unwrap_or(true)
                    && let Ok(adapter) = self.build_client_adapter(client_row)
                {
                    let _ = adapter.remove(ext_id, true).await;
                }
                self.try_trigger_fallback_search(td, td_eps).await;
                return Ok(());
            }
        }

        if disc.video_files.is_empty() {
            tracing::warn!(
                tracked_download_id = td.id,
                release_title = %td.release_title,
                output_path = %output_path.display(),
                "CDH moving download to NeedsManualImport: no video files found in completed download"
            );
            self.mark_needs_manual(
                td.id,
                importing_state,
                "No video files found in completed download",
                summary,
            )
            .await?;
            return Ok(());
        }

        let import_plan = match self.plan_import_files(td, &disc.video_files, td_eps).await {
            Ok(p) => p,
            Err(reason) => {
                let clean_reason = redact_urls_in_text(&reason);
                tracing::warn!(
                    tracked_download_id = td.id,
                    release_title = %td.release_title,
                    error = %clean_reason,
                    "CDH moving download to NeedsManualImport: could not plan file import"
                );
                self.mark_needs_manual(td.id, importing_state, &clean_reason, summary)
                    .await?;
                return Ok(());
            }
        };

        let mut import_errors = Vec::new();
        let mut any_already_in_place = false;
        for (video_path, file_eps) in import_plan {
            let mode = if protocol == DownloadProtocol::Torrent {
                if media_cfg.use_hardlinks {
                    ImportMode::HardlinkOrCopy
                } else {
                    ImportMode::Copy
                }
            } else {
                ImportMode::Move
            };
            match self
                .importer
                .import_file(ImportFileRequest {
                    source_path: video_path.clone(),
                    version_target_id: target_id,
                    episode_ids: file_eps,
                    mode,
                    replace_existing: true,
                    tracked_download_id: Some(TrackedDownloadId::new(td.id)),
                    source_title: Some(td.release_title.clone()),
                    protocol: Some(protocol),
                    indexer_name: td.indexer_name.clone(),
                    download_client_name: Some(client_row.name.clone()),
                })
                .await
            {
                Ok(res) => {
                    if res.transfer_outcome == TransferOutcome::AlreadyInPlace {
                        any_already_in_place = true;
                    }
                }
                Err(e) => {
                    let name = video_path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("file");
                    import_errors.push(format!("{name}: {}", redact_urls_in_text(&e.to_string())));
                }
            }
        }

        if !import_errors.is_empty() {
            tracing::warn!(
                tracked_download_id = td.id,
                release_title = %td.release_title,
                errors = %import_errors.join("; "),
                "CDH moving download to NeedsManualImport: import_file failed"
            );
            self.mark_needs_manual(
                td.id,
                importing_state,
                &format!(
                    "Import requires manual intervention: {}",
                    import_errors.join("; ")
                ),
                summary,
            )
            .await?;
            return Ok(());
        }

        let seeding_done = is_seeding_finished(live, td_eps, auto_cfg, indexer_opt);
        let (event, msg, should_remove_now) = if any_already_in_place {
            tracing::info!(
                tracked_download_id = td.id,
                client_id = client_row.id,
                client_name = %client_row.name,
                external_id = %ext_id,
                "CDH imported file(s) already in place; skipping client deletion and ImportedSeeding to protect live library files"
            );
            (
                DownloadEvent::ImportSucceededFinal,
                "Imported (already in place; skipped client file deletion)",
                false,
            )
        } else if protocol == DownloadProtocol::Torrent
            && matches!(status, "seeding" | "completed")
            && client_row.remove_completed
            && !seeding_done
        {
            (
                DownloadEvent::ImportSucceededSeeding,
                "Imported; seeding in torrent client",
                false,
            )
        } else if protocol == DownloadProtocol::Torrent
            && client_row.remove_completed
            && seeding_done
        {
            (
                DownloadEvent::ImportSucceededFinal,
                "Imported; seeding goal met",
                true,
            )
        } else {
            (
                DownloadEvent::ImportSucceededFinal,
                "Imported",
                client_row.remove_completed && protocol != DownloadProtocol::Torrent,
            )
        };

        let mut final_event = event;
        let mut final_msg = msg;
        if should_remove_now {
            if self
                .has_non_terminal_sibling_for_external_id(td.id, client_row.id, ext_id)
                .await?
            {
                tracing::info!(
                    tracked_download_id = td.id,
                    client_id = client_row.id,
                    client_name = %client_row.name,
                    external_id = %ext_id,
                    "CDH skipping post-import client removal because another non-terminal tracked download shares the same external_id"
                );
            } else if let Ok(adapter) = self.build_client_adapter(client_row)
                && let Err(err) = adapter.remove(ext_id, true).await
            {
                tracing::warn!(
                    tracked_download_id = td.id,
                    client_name = %client_row.name,
                    error = %redact_urls_in_text(&err.to_string()),
                    "CDH failed to remove completed download from client"
                );
                if protocol == DownloadProtocol::Torrent {
                    final_event = DownloadEvent::ImportSucceededSeeding;
                    final_msg = "Imported; client cleanup pending retry";
                }
            }
        }

        if let Ok(final_state) = importing_state.transition(final_event)
            && self
                .transition_simple(
                    td.id,
                    importing_state,
                    final_state,
                    Some(final_msg),
                    Some(Utc::now()),
                )
                .await?
        {
            summary.imported += 1;
            if protocol == DownloadProtocol::Torrent
                && auto_cfg
                    .cross_seed_webhook_url
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|u| !u.is_empty())
            {
                let ext_clone = ext_id.to_string();
                let path_str = output_path.to_string_lossy().to_string();
                let td_id = td.id;
                let _ = self
                    .db
                    .write_tx(|tx| {
                        let ext_clone = ext_clone.clone();
                        let path_str = path_str.clone();
                        Box::pin(async move {
                            OutboxDispatcher::enqueue_in_tx(
                                tx,
                                OutboxEventInput {
                                    topic: OUTBOX_TOPIC_CROSS_SEED_WEBHOOK.to_string(),
                                    dedup_key: Some(format!("cross_seed:{td_id}:{ext_clone}")),
                                    payload: json!({
                                        "info_hash": ext_clone,
                                        "path": path_str,
                                    }),
                                },
                            )
                            .await?;
                            Ok::<_, CoreError>(())
                        })
                    })
                    .await;
            }
        }
        Ok(())
    }

    async fn has_non_terminal_sibling_for_external_id(
        &self,
        td_id: i64,
        client_id: i64,
        ext_id: &str,
    ) -> Result<bool, CoreError> {
        let ext_lower = ext_id.trim().to_ascii_lowercase();
        if ext_lower.is_empty() {
            return Ok(false);
        }
        let conn = self.db.read().conn();
        let siblings = tracked_downloads::Entity::find()
            .filter(tracked_downloads::Column::ClientId.eq(client_id))
            .filter(tracked_downloads::Column::Id.ne(td_id))
            .filter(tracked_downloads::Column::State.is_not_in([
                "imported",
                "failed",
                "removed",
                "cancelled",
            ]))
            .filter(tracked_downloads::Column::ExternalId.is_not_null())
            .all(conn)
            .await?;
        Ok(siblings.iter().any(|s| {
            s.external_id
                .as_deref()
                .is_some_and(|e| e.trim().to_ascii_lowercase() == ext_lower)
        }))
    }

    async fn mark_needs_manual(
        &self,
        td_id: i64,
        importing_state: DownloadState,
        reason: &str,
        summary: &mut CdhCycleSummary,
    ) -> Result<(), CoreError> {
        let manual = importing_state
            .transition(DownloadEvent::ImportNeedsManual)
            .unwrap_or(DownloadState::NeedsManualImport);
        let _ = self
            .transition_simple(td_id, importing_state, manual, Some(reason), None)
            .await?;
        summary.needs_manual += 1;
        Ok(())
    }

    pub(super) async fn transition_simple(
        &self,
        td_id: i64,
        expected_state: DownloadState,
        next_state: DownloadState,
        status_message: Option<&str>,
        imported_at: Option<chrono::DateTime<Utc>>,
    ) -> Result<bool, CoreError> {
        let now = Utc::now().fixed_offset();
        let release_claim = !next_state.holds_active_claim();
        let msg = status_message.map(str::to_string);
        self.db
            .write_tx(|tx| {
                let msg = msg.clone();
                Box::pin(async move {
                    let mut upd = tracked_downloads::Entity::update_many()
                        .col_expr(
                            tracked_downloads::Column::State,
                            sea_orm::sea_query::Expr::value(next_state.as_str()),
                        )
                        .col_expr(
                            tracked_downloads::Column::UpdatedAt,
                            sea_orm::sea_query::Expr::value(now),
                        );
                    if let Some(m) = msg {
                        upd = upd.col_expr(
                            tracked_downloads::Column::StatusMessage,
                            sea_orm::sea_query::Expr::value(m),
                        );
                    }
                    if let Some(imp) = imported_at {
                        upd = upd.col_expr(
                            tracked_downloads::Column::ImportedAt,
                            sea_orm::sea_query::Expr::value(Some(imp.fixed_offset())),
                        );
                    }
                    let res = upd
                        .filter(tracked_downloads::Column::Id.eq(td_id))
                        .filter(tracked_downloads::Column::State.eq(expected_state.as_str()))
                        .exec(tx)
                        .await?;
                    if res.rows_affected == 0 {
                        return Ok::<_, CoreError>(false);
                    }
                    if release_claim {
                        active_download_claims::Entity::delete_many()
                            .filter(active_download_claims::Column::TrackedDownloadId.eq(td_id))
                            .exec(tx)
                            .await?;
                    }
                    Ok::<_, CoreError>(true)
                })
            })
            .await
    }

    pub(super) async fn fail_and_blocklist_tracked(
        &self,
        td: &tracked_downloads::Model,
        expected_state: DownloadState,
        client_row: &download_clients::Model,
        next_state: DownloadState,
        reason: &str,
        history_event: ActivityEventType,
    ) -> Result<bool, CoreError> {
        let td_id = td.id;
        let now = Utc::now().fixed_offset();
        let reason_owned = reason.to_string();
        let client_name = client_row.name.clone();
        let updated = self
            .db
            .write_tx(|tx| {
                let reason_owned = reason_owned.clone();
                let client_name = client_name.clone();
                Box::pin(async move {
                    let res = tracked_downloads::Entity::update_many()
                        .col_expr(
                            tracked_downloads::Column::State,
                            sea_orm::sea_query::Expr::value(next_state.as_str()),
                        )
                        .col_expr(
                            tracked_downloads::Column::StatusMessage,
                            sea_orm::sea_query::Expr::value(reason_owned.clone()),
                        )
                        .col_expr(
                            tracked_downloads::Column::UpdatedAt,
                            sea_orm::sea_query::Expr::value(now),
                        )
                        .filter(tracked_downloads::Column::Id.eq(td_id))
                        .filter(tracked_downloads::Column::State.eq(expected_state.as_str()))
                        .exec(tx)
                        .await?;
                    if res.rows_affected == 0 {
                        return Ok::<_, CoreError>(false);
                    }
                    if let Some(row) = tracked_downloads::Entity::find_by_id(td_id).one(tx).await? {
                        active_download_claims::Entity::delete_many()
                            .filter(active_download_claims::Column::TrackedDownloadId.eq(td_id))
                            .exec(tx)
                            .await?;

                        download_blocklist::ActiveModel {
                            media_item_id: Set(row.media_item_id),
                            indexer_name: Set(row.indexer_name.clone()),
                            protocol: Set(row.protocol.clone()),
                            release_title: Set(row.release_title.clone()),
                            download_id: Set(row.external_id.clone()),
                            reason: Set(reason_owned.clone()),
                            created_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;

                        activity_history::ActiveModel {
                            event_type: Set(history_event.as_str().to_string()),
                            media_item_id: Set(row.media_item_id),
                            version_target_id: Set(row.version_target_id),
                            episode_id: Set(None),
                            tracked_download_id: Set(Some(td_id)),
                            source_title: Set(row.release_title),
                            quality: Set(row.quality),
                            custom_format_score: Set(row.custom_format_score),
                            protocol: Set(Some(row.protocol)),
                            indexer_name: Set(row.indexer_name),
                            download_client_name: Set(Some(client_name)),
                            details_json: Set(json!({ "reason": reason_owned }).to_string()),
                            created_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                    }
                    Ok::<_, CoreError>(true)
                })
            })
            .await?;

        if updated {
            self.events.publish(DomainEvent::DownloadFailed {
                tracked_download_id: TrackedDownloadId::new(td_id),
                media_item_id: td.media_item_id.map(MediaItemId::new),
                title: td.release_title.clone(),
                reason: reason.to_string(),
            });
        }
        Ok(updated)
    }

    async fn record_import_retry(
        &self,
        td: &tracked_downloads::Model,
        cur_state: DownloadState,
        msg: &str,
    ) -> Result<bool, CoreError> {
        const MAX_IMPORT_RETRIES: i32 = 3;
        let next_retry = td.retry_count.saturating_add(1);
        let reached_max = next_retry >= MAX_IMPORT_RETRIES;
        let now = Utc::now().fixed_offset();
        let td_id = td.id;
        let msg_owned = msg.to_string();

        if reached_max {
            let Ok(next_state) = cur_state.transition(DownloadEvent::ImportNeedsManual) else {
                return Ok(false);
            };
            self.db
                .write_tx(|tx| {
                    let msg_owned = msg_owned.clone();
                    Box::pin(async move {
                        let res = tracked_downloads::Entity::update_many()
                            .col_expr(
                                tracked_downloads::Column::RetryCount,
                                sea_orm::sea_query::Expr::value(next_retry),
                            )
                            .col_expr(
                                tracked_downloads::Column::State,
                                sea_orm::sea_query::Expr::value(next_state.as_str()),
                            )
                            .col_expr(
                                tracked_downloads::Column::StatusMessage,
                                sea_orm::sea_query::Expr::value(msg_owned),
                            )
                            .col_expr(
                                tracked_downloads::Column::UpdatedAt,
                                sea_orm::sea_query::Expr::value(now),
                            )
                            .filter(tracked_downloads::Column::Id.eq(td_id))
                            .filter(tracked_downloads::Column::State.eq(cur_state.as_str()))
                            .exec(tx)
                            .await?;
                        Ok::<_, CoreError>(res.rows_affected > 0)
                    })
                })
                .await
        } else {
            self.db
                .write_tx(|tx| {
                    let msg_owned = msg_owned.clone();
                    Box::pin(async move {
                        tracked_downloads::Entity::update_many()
                            .col_expr(
                                tracked_downloads::Column::RetryCount,
                                sea_orm::sea_query::Expr::value(next_retry),
                            )
                            .col_expr(
                                tracked_downloads::Column::StatusMessage,
                                sea_orm::sea_query::Expr::value(msg_owned),
                            )
                            .col_expr(
                                tracked_downloads::Column::UpdatedAt,
                                sea_orm::sea_query::Expr::value(now),
                            )
                            .filter(tracked_downloads::Column::Id.eq(td_id))
                            .filter(tracked_downloads::Column::State.eq(cur_state.as_str()))
                            .exec(tx)
                            .await?;
                        Ok::<_, CoreError>(())
                    })
                })
                .await?;
            Ok(false)
        }
    }

    async fn set_stalled_since(
        &self,
        td_id: i64,
        stalled_since: Option<chrono::DateTime<Utc>>,
    ) -> Result<(), CoreError> {
        let now = Utc::now().fixed_offset();
        let val = stalled_since.map(|dt| dt.fixed_offset());
        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    tracked_downloads::Entity::update_many()
                        .col_expr(
                            tracked_downloads::Column::StalledSince,
                            sea_orm::sea_query::Expr::value(val),
                        )
                        .col_expr(
                            tracked_downloads::Column::UpdatedAt,
                            sea_orm::sea_query::Expr::value(now),
                        )
                        .filter(tracked_downloads::Column::Id.eq(td_id))
                        .exec(tx)
                        .await?;
                    Ok::<_, CoreError>(())
                })
            })
            .await
    }

    async fn try_trigger_fallback_search(
        &self,
        td: &tracked_downloads::Model,
        td_eps: &[EpisodeId],
    ) {
        if td.fallback_triggered {
            return;
        }
        let Some(target_id) = td.version_target_id else {
            return;
        };
        let td_id = td.id;
        let now = Utc::now().fixed_offset();
        let claimed = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let res = tracked_downloads::Entity::update_many()
                        .col_expr(
                            tracked_downloads::Column::FallbackTriggered,
                            sea_orm::sea_query::Expr::value(true),
                        )
                        .col_expr(
                            tracked_downloads::Column::UpdatedAt,
                            sea_orm::sea_query::Expr::value(now),
                        )
                        .filter(tracked_downloads::Column::Id.eq(td_id))
                        .filter(tracked_downloads::Column::FallbackTriggered.eq(false))
                        .exec(tx)
                        .await?;
                    Ok::<_, CoreError>(res.rows_affected == 1)
                })
            })
            .await
            .unwrap_or(false);
        if !claimed {
            return;
        }

        let (season, episode) = if td_eps.len() == 1 {
            match episodes::Entity::find_by_id(td_eps[0].as_i64())
                .one(self.db.read().conn())
                .await
            {
                Ok(Some(ep)) => (Some(ep.season_number), Some(ep.episode_number)),
                _ => (None, None),
            }
        } else {
            (None, None)
        };

        match self
            .auto_search_and_grab_detailed(VersionTargetId::new(target_id), season, episode)
            .await
        {
            Ok(outcome) if outcome.grabbed > 0 => {
                let mark_now = Utc::now().fixed_offset();
                let _ = self
                    .db
                    .write_tx(|tx| {
                        Box::pin(async move {
                            tracked_downloads::Entity::update_many()
                                .col_expr(
                                    tracked_downloads::Column::FallbackTriggered,
                                    sea_orm::sea_query::Expr::value(true),
                                )
                                .col_expr(
                                    tracked_downloads::Column::UpdatedAt,
                                    sea_orm::sea_query::Expr::value(mark_now),
                                )
                                .filter(tracked_downloads::Column::VersionTargetId.eq(target_id))
                                .filter(tracked_downloads::Column::Id.gt(td_id))
                                .filter(
                                    tracked_downloads::Column::State
                                        .is_not_in(["imported", "failed", "removed"]),
                                )
                                .exec(tx)
                                .await?;
                            Ok::<_, CoreError>(())
                        })
                    })
                    .await;
            }
            Ok(_) => {}
            Err(err) => {
                tracing::warn!(
                    tracked_download_id = td_id,
                    target_id,
                    error = %redact_urls_in_text(&err.to_string()),
                    "CDH automatic fallback search failed"
                );
            }
        }
    }
}
