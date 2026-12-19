use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use chrono::{Duration, Utc};
use marquee_db::entities::{
    active_download_claims, activity_history, download_blocklist, download_clients, episodes,
    indexers, pending_delayed_grabs, tracked_downloads,
};
use marquee_domain::hygiene::{CompiledHygienePolicy, HygieneVerdict};
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::{
    ActivityEventType, DownloadClientType, DownloadEvent, DownloadProtocol, DownloadState,
    EpisodeId, MediaItemId, TrackedDownloadId, VersionTargetId,
};
use marquee_integrations::downloads::{
    QueueItem, RemotePathMappingRule, blackhole, is_blackhole, supports_relocate,
};
use marquee_integrations::http::redact_urls_in_text;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::acquisition::AcquisitionService;
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::importer::{ImportFileRequest, ImportMode};
use crate::media_fs::{
    OUTBOX_TOPIC_CROSS_SEED_WEBHOOK, OUTBOX_TOPIC_NOTIFICATION_DISPATCH, TransferOutcome,
    load_hygiene_policy, load_media_management_config,
};
use crate::outbox::{OutboxDispatcher, OutboxEventInput};
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

use super::discovery::{discover_output_files, validate_output_path_safety};
use super::{
    CdhCycleSummary, apply_mapped_path, category_matches, has_active_unpack_markers, is_hex_of_len,
    is_ready_to_import, is_seeding_finished, load_tracked_episodes_map, normalize_match_title,
    path_is_within, relocation_moving_ceiling_minutes, relocation_timeout_minutes,
    resolve_relocate_target,
};

struct PolledQueues {
    polled_clients: HashMap<i64, bool>,
    live_items: HashMap<(i64, String), QueueItem>,
}

enum EarlyHygieneResult {
    Continue,
    BlockedAndRemoved,
}

const DEFAULT_VANISH_GRACE_SECS: i64 = 300;
const BLACKHOLE_VANISH_GRACE_SECS: i64 = 7 * 86_400;
const UNPACK_WAIT_WINDOW_MINS: i64 = 45;
const UNPACK_WAIT_STATUS_PREFIX: &str =
    "Download still unpacking or writing partial files (.part / .!qB / _UNPACK_ / .tmp / .!ut)";
const PACKED_ARCHIVE_WAIT_STATUS_PREFIX: &str =
    "Download contains packed archives awaiting extraction";
/// Minimum sustained speed (16 KiB/s) required to clear an already-active `stalled_since`
/// timer when `min_download_speed_kbps == 0`, preventing a dead torrent oscillating
/// `0 B/s <-> 2 KB/s` from resetting the stalled timer indefinitely.
const STALLED_RECOVERY_MIN_BPS: u64 = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlowOrStalledReason {
    MetadataStuck,
    StalledZeroSpeed,
    SlowSpeed,
    ExcessiveEta,
}

fn vanish_grace_seconds(client_type: Option<DownloadClientType>) -> i64 {
    if client_type.is_some_and(is_blackhole) {
        BLACKHOLE_VANISH_GRACE_SECS
    } else {
        DEFAULT_VANISH_GRACE_SECS
    }
}

fn find_live_item<'a>(
    live_items: &'a HashMap<(i64, String), QueueItem>,
    client_id: i64,
    ext_id: &str,
    is_bh: bool,
) -> Option<&'a QueueItem> {
    let ext_lower = ext_id.trim().to_ascii_lowercase();
    if let Some(exact) = live_items.get(&(client_id, ext_lower.clone())) {
        return Some(exact);
    }
    if is_bh {
        return live_items.iter().find_map(|((cid, _), item)| {
            (*cid == client_id && blackhole::matches_external_id(&item.external_id, ext_id))
                .then_some(item)
        });
    }
    // BitTorrent v2 SHA-256 (64-char hex) <-> 40-char truncated torrent ID matching.
    if is_hex_of_len(&ext_lower, 64) {
        let prefix40 = &ext_lower[..40];
        if let Some(item) = live_items.get(&(client_id, prefix40.to_string())) {
            return Some(item);
        }
    } else if is_hex_of_len(&ext_lower, 40)
        && let Some((_, item)) = live_items.iter().find(|((cid, k), _)| {
            *cid == client_id && is_hex_of_len(k, 64) && k.starts_with(&ext_lower)
        })
    {
        return Some(item);
    }
    None
}

fn is_download_stalled(status: &str, live: &QueueItem) -> bool {
    // NEVER treat queued/waiting/allocating/checking/paused downloads as stalled.
    !live.is_metadata_stalled
        && matches!(status, "downloading" | "stalled")
        && live.progress_pct < 100.0
        && live.download_speed_bps == 0
        && (live.is_stalled || live.seeder_count == Some(0))
}

fn classify_slow_or_stalled(
    status: &str,
    live: &QueueItem,
    cfg: &AutomationSettings,
) -> Option<SlowOrStalledReason> {
    if live.is_metadata_stalled {
        return Some(SlowOrStalledReason::MetadataStuck);
    }
    if !matches!(status, "downloading" | "stalled") || live.progress_pct >= 100.0 {
        return None;
    }
    // Progress guard (private-tracker H&R & nearly-complete protection): skip stalled/slow
    // eviction once download progress reaches the configured ceiling (unless 100%).
    let max_prog = cfg.stalled_max_progress_pct.clamp(0, 100);
    if max_prog < 100 && live.progress_pct >= f64::from(max_prog) {
        return None;
    }
    if is_download_stalled(status, live) {
        return Some(SlowOrStalledReason::StalledZeroSpeed);
    }
    let min_kbps = u64::try_from(cfg.min_download_speed_kbps.max(0)).unwrap_or(0);
    if min_kbps > 0 && live.download_speed_bps < min_kbps.saturating_mul(1024) {
        return Some(SlowOrStalledReason::SlowSpeed);
    }
    let max_eta_hrs = i64::from(cfg.max_download_eta_hours.max(0));
    if max_eta_hrs > 0
        && let Some(eta_secs) = live.eta_seconds
        && eta_secs > max_eta_hrs.saturating_mul(3600)
    {
        return Some(SlowOrStalledReason::ExcessiveEta);
    }
    None
}

/// Returns true only when a previously stalled/slow download has genuinely recovered speed
/// (above the hysteresis floor) or entered a non-downloading state / protected progress range,
/// preventing tiny `1-2 KB/s` protocol/DHT blips from resetting `stalled_since` forever.
fn has_recovered_from_stall(status: &str, live: &QueueItem, cfg: &AutomationSettings) -> bool {
    if !matches!(status, "downloading" | "stalled") {
        return true;
    }
    let max_prog = cfg.stalled_max_progress_pct.clamp(0, 100);
    if max_prog < 100 && live.progress_pct >= f64::from(max_prog) {
        return true;
    }
    let min_bps = u64::try_from(cfg.min_download_speed_kbps.max(0))
        .unwrap_or(0)
        .saturating_mul(1024);
    let recovery_floor = min_bps.max(STALLED_RECOVERY_MIN_BPS);
    let eta_ok = cfg.max_download_eta_hours <= 0
        || live
            .eta_seconds
            .is_none_or(|e| e <= i64::from(cfg.max_download_eta_hours).saturating_mul(3600));
    live.download_speed_bps >= recovery_floor && eta_ok
}

fn is_corrupt_media_import_error(err: &CoreError) -> bool {
    match err {
        CoreError::Validation {
            message,
            field: Some(f),
        } if f == "source_path" => {
            let lower = message.to_ascii_lowercase();
            lower.contains("corrupt")
                || lower.contains("no playable video stream")
                || lower.contains("failed ffprobe media verification")
                || lower.contains("0 bytes")
        }
        _ => false,
    }
}

fn find_matching_external_id_candidates<'a>(
    td_client_id: i64,
    release_title: &str,
    expected_category: Option<&str>,
    live_items: &'a HashMap<(i64, String), QueueItem>,
    claimed_ext_ids: &HashSet<(i64, String)>,
) -> Vec<&'a QueueItem> {
    let want_title = normalize_match_title(release_title);
    live_items
        .iter()
        .filter(|((cid, _), item)| {
            *cid == td_client_id
                && !claimed_ext_ids
                    .contains(&(td_client_id, item.external_id.to_ascii_lowercase()))
                && normalize_match_title(&item.title) == want_title
                && category_matches(expected_category, item.category.as_deref(), &item.labels)
        })
        .map(|(_, item)| item)
        .collect()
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
            .poll_enabled_download_clients(&clients, &active_rows, &mappings, &cancel, &mut summary)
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
                    auto_cfg.auto_blocklist_on_failure,
                    &mut summary,
                    &mut any_changed,
                )
                .await?
            else {
                continue;
            };

            let client_type = client_row.client_type.parse::<DownloadClientType>().ok();
            let is_bh = client_type.is_some_and(is_blackhole);

            let Some(live) = find_live_item(&polled.live_items, td_client_id, &ext_id, is_bh)
            else {
                // ImportedSeeding torrents that disappear from a healthy client are done seeding.
                // For active downloads, wait 300s after grabbed_at before marking Removed so
                // asynchronous torrent additions (e.g. qBittorrent/rTorrent) have time to appear.
                // Blackhole clients only scan `completed_path` and cannot see in-progress external
                // downloads, so use a multi-day (7-day) stale threshold instead of 300s.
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
            let td_eps = ep_map.get(&td.id).map(Vec::as_slice).unwrap_or(&[]);
            let indexer_opt = td.indexer_id.and_then(|id| indexers_by_id.get(&id));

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
                        error = %redact_urls_in_text(&msg),
                        "Skipping auto-eviction for tracker error on skip_stalled_strikes indexer (>= 5% progress) to protect private-tracker H&R standing"
                    );
                    continue;
                }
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
                            auto_cfg.auto_blocklist_on_failure,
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
                        let _ = adapter.remove(&live.external_id, true).await;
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
                        &live.external_id,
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
                        let mut remove_failed = false;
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
                                && let Err(err) = adapter.remove(&live.external_id, true).await
                            {
                                tracing::warn!(
                                    tracked_download_id = td.id,
                                    client_name = %client_row.name,
                                    error = %redact_urls_in_text(&err.to_string()),
                                    "CDH failed to remove finished seeding torrent; will retry next cycle"
                                );
                                remove_failed = true;
                                let _ = self
                                    .transition_simple(
                                        td.id,
                                        next_state,
                                        cur_state,
                                        Some("Imported; client cleanup pending retry"),
                                        None,
                                    )
                                    .await;
                            }
                        }
                        if !remove_failed {
                            any_changed = true;
                            summary.seeding_completed += 1;
                        }
                    }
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
                        .map(|tpl| resolve_relocate_target(tpl, live.category.as_deref()))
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

            // Active progress transition Queued -> Downloading, plus stalled cleanup.
            // Client-initiated `"moving"` (e.g. SABnzbd/NZBGet post-process move or qBittorrent
            // incomplete->complete move) stays in active Downloading rather than entering
            // `Relocating`, which is reserved strictly for Marquee-initiated pre-import relocation.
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

                // Fast-fail permanent release-specific tracker rejections (e.g. unregistered,
                // deleted, banned, trumped) when a torrent is stalled/0 B/s so dead grabs do not
                // sit through the full stalled window. Protects private-tracker H&R standing by
                // skipping exempt indexers once >= 5% has been downloaded.
                if protocol == DownloadProtocol::Torrent
                    && matches!(
                        effective_state,
                        DownloadState::Queued | DownloadState::Downloading
                    )
                    && live.progress_pct < 100.0
                    && (live.is_metadata_stalled || live.is_stalled || live.download_speed_bps == 0)
                    && (!exempt || live.progress_pct < 5.0)
                    && let Ok(adapter) = self.build_client_adapter(client_row)
                    && let Ok(Some(tracker_err)) = adapter.tracker_error(&live.external_id).await
                    && let Ok(next_state) = effective_state.transition(DownloadEvent::DownloadFailed)
                {
                    let msg = format!("Fatal tracker error: {tracker_err}");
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
                        {
                            let _ = adapter.remove(&live.external_id, true).await;
                        }
                        self.try_trigger_fallback_search(&td, td_eps).await;
                    }
                    continue;
                }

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
                    } else if let Some(reason) =
                        classify_slow_or_stalled(&status, live, &auto_cfg)
                    {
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
                                        let _ = adapter.remove(&live.external_id, true).await;
                                    }
                                    self.try_trigger_fallback_search(&td, td_eps).await;
                                }
                            }
                        } else {
                            let _ = self.set_stalled_since(td.id, Some(now_utc)).await;
                        }
                    } else if td.stalled_since.is_some()
                        && has_recovered_from_stall(&status, live, &auto_cfg)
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
        active_rows: &[tracked_downloads::Model],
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
                    // Look up any tracked IDs for this client that aged past the client's default
                    // history window (e.g. SABnzbd/NZBGet servers with >150 history entries).
                    let is_bh = c
                        .client_type
                        .parse::<DownloadClientType>()
                        .ok()
                        .is_some_and(is_blackhole);
                    let missing_ids: Vec<String> = active_rows
                        .iter()
                        .filter(|td| td.client_id == Some(c.id))
                        .filter_map(|td| {
                            let ext = td.external_id.as_deref()?.trim();
                            if ext.is_empty() {
                                return None;
                            }
                            find_live_item(&live_items, c.id, ext, is_bh)
                                .is_none()
                                .then(|| ext.to_string())
                        })
                        .collect();
                    if !missing_ids.is_empty()
                        && let Ok(extra_items) = adapter.lookup_missing_ids(&missing_ids).await
                    {
                        for mut item in extra_items {
                            apply_mapped_path(&c.base_url, &cid_str, &mut item, mappings);
                            live_items.insert((c.id, item.external_id.to_ascii_lowercase()), item);
                        }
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
        auto_blocklist_on_failure: bool,
        summary: &mut CdhCycleSummary,
        any_changed: &mut bool,
    ) -> Result<Option<String>, CoreError> {
        if let Some(e) = td.external_id.as_deref()
            && !e.trim().is_empty()
        {
            return Ok(Some(e.trim().to_string()));
        }

        let td_client_id = client_row.id;
        let candidates = find_matching_external_id_candidates(
            td_client_id,
            &td.release_title,
            td.category.as_deref(),
            live_items,
            claimed_ext_ids,
        );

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
            && self
                .fail_and_blocklist_tracked(
                    td,
                    cur_state,
                    client_row,
                    next_state,
                    "Tracked download has no external_id and could not be matched in client after 10 minutes",
                    ActivityEventType::Failed,
                    auto_blocklist_on_failure,
                )
                .await?
        {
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
        live_ext_id: &str,
        read_only_mode: bool,
        auto_blocklist_on_failure: bool,
        compiled_hygiene: &CompiledHygienePolicy,
        summary: &mut CdhCycleSummary,
        any_changed: &mut bool,
    ) -> Result<EarlyHygieneResult, CoreError> {
        let Ok(adapter) = self.build_client_adapter(client_row) else {
            return Ok(EarlyHygieneResult::Continue);
        };
        let Ok(entries) = adapter.list_files(live_ext_id).await else {
            return Ok(EarlyHygieneResult::Continue);
        };
        if entries.is_empty() {
            return Ok(EarlyHygieneResult::Continue);
        }

        let paths: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
        match compiled_hygiene.inspect(&paths) {
            HygieneVerdict::PackedArchiveOnly
                if compiled_hygiene.block_packed_archives()
                    && compiled_hygiene.packed_archive_wait_mins() == 0 =>
            {
                if let Ok(next_state) = cur_state.transition(DownloadEvent::DownloadFailed) {
                    let offending = paths.first().copied().unwrap_or("archive");
                    let msg = format!(
                        "Blocked by download hygiene policy: packed_archive_only ({offending})"
                    );
                    if self
                        .fail_and_blocklist_tracked(
                            td,
                            cur_state,
                            client_row,
                            next_state,
                            &msg,
                            ActivityEventType::ImportFailed,
                            auto_blocklist_on_failure,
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
                            let _ = adapter.remove(live_ext_id, true).await;
                        }
                        return Ok(EarlyHygieneResult::BlockedAndRemoved);
                    }
                }
                Ok(EarlyHygieneResult::Continue)
            }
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
                            auto_blocklist_on_failure,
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
                            let _ = adapter.remove(live_ext_id, true).await;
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

        // Opt-in pre-import torrent relocation (relocation-capable torrent clients only)
        if cur_state != DownloadState::Relocating
            && protocol == DownloadProtocol::Torrent
            && client_type.is_some_and(supports_relocate)
            && let Some(raw_reloc_path) = client_row
                .seed_relocate_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            let reloc_path = resolve_relocate_target(raw_reloc_path, live.category.as_deref());
            let already_relocated = live
                .remote_output_path
                .as_deref()
                .is_some_and(|r| path_is_within(r, &reloc_path));
            if !already_relocated {
                match self.build_client_adapter(client_row) {
                    Ok(adapter) => match adapter.relocate(&live.external_id, &reloc_path).await {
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

        // Guard against symlink traversal / data_dir overlap before inspecting unpack markers.
        let safety_path = output_path.clone();
        let safety_data_dir = self.data_dir.clone();
        let path_safety = tokio::task::spawn_blocking(move || {
            validate_output_path_safety(&safety_path, safety_data_dir.as_deref())
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("Output path safety check panicked: {e}")))?;
        if let Err(e) = path_safety {
            let reason = format!(
                "Output path rejected: {}",
                redact_urls_in_text(&e.to_string())
            );
            if let Ok(importing_state) = cur_state.transition(DownloadEvent::ImportStarted)
                && self
                    .transition_simple(td.id, cur_state, importing_state, Some("Importing"), None)
                    .await?
            {
                self.mark_needs_manual(td.id, importing_state, &reason, summary)
                    .await?;
                *any_changed = true;
            }
            return Ok(());
        }

        // Guard against active unpacking / partial writes (.part / .!qB / _UNPACK_ / .tmp / .!ut)
        // using a dedicated 45-minute wait window without burning `retry_count`.
        let unpack_check_path = output_path.clone();
        let unpacking =
            tokio::task::spawn_blocking(move || has_active_unpack_markers(&unpack_check_path))
                .await
                .unwrap_or(false);
        if unpacking {
            if self.record_unpack_wait(td, cur_state, summary).await? {
                *any_changed = true;
            }
            return Ok(());
        }

        let disc = match discover_output_files(output_path.clone(), self.data_dir.clone()).await {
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

        let all_str: Vec<String> = disc
            .all_paths
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        let all_refs: Vec<&str> = all_str.iter().map(String::as_str).collect();
        let disk_verdict = compiled_hygiene.inspect(&all_refs);

        // Give external unpackers (e.g. Unpackerr) the configured wait window before leaving
        // `cur_state`, or fail/blocklist immediately when `block_packed_archives` + wait=0.
        if matches!(disk_verdict, HygieneVerdict::PackedArchiveOnly) {
            let wait_mins = i64::from(compiled_hygiene.packed_archive_wait_mins());
            if self
                .handle_packed_archive_only(
                    td,
                    cur_state,
                    client_row,
                    ext_id,
                    live,
                    td_eps,
                    media_cfg,
                    auto_cfg,
                    compiled_hygiene.block_packed_archives(),
                    wait_mins,
                    summary,
                )
                .await?
            {
                *any_changed = true;
            }
            return Ok(());
        }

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

        match disk_verdict {
            HygieneVerdict::Clean | HygieneVerdict::PackedArchiveOnly => {}
            HygieneVerdict::Blocked {
                reason,
                offending_file,
            } => {
                let failed = importing_state
                    .transition(DownloadEvent::DownloadFailed)
                    .unwrap_or(DownloadState::Failed);
                let msg =
                    format!("Blocked by download hygiene policy: {reason} ({offending_file})");
                if self
                    .fail_and_blocklist_tracked(
                        td,
                        importing_state,
                        client_row,
                        failed,
                        &msg,
                        ActivityEventType::ImportFailed,
                        auto_cfg.auto_blocklist_on_failure,
                    )
                    .await?
                {
                    summary.failed += 1;
                    if !media_cfg.read_only_mode
                        && client_row.remove_failed
                        && !self
                            .has_non_terminal_sibling_for_external_id(td.id, client_row.id, ext_id)
                            .await
                            .unwrap_or(true)
                        && let Ok(adapter) = self.build_client_adapter(client_row)
                    {
                        let _ = adapter.remove(&live.external_id, true).await;
                    }
                    self.try_trigger_fallback_search(td, td_eps).await;
                }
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

        let import_plan = match self.plan_import_files(td, &disc, td_eps).await {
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
        let mut imported_count = 0usize;
        let mut all_corrupt_media_errors = true;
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
                    episode_ids: file_eps.clone(),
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
                    imported_count += 1;
                    if res.transfer_outcome == TransferOutcome::AlreadyInPlace {
                        any_already_in_place = true;
                    }
                    // Release this file's episode claims immediately so partial season-pack
                    // failures never leave orphan claims deadlocking manual import, and refresh
                    // `tracked_downloads.updated_at` so long multi-file copies are never reaped
                    // by `recover_stuck_downloads`.
                    let td_id_raw = td.id;
                    let claim_keys: Vec<String> = file_eps
                        .iter()
                        .map(|eid| format!("target:{}:ep:{}", target_id.as_i64(), eid.as_i64()))
                        .collect();
                    let heartbeat_now = Utc::now().fixed_offset();
                    let _ = self
                        .db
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
                                tracked_downloads::Entity::update_many()
                                    .col_expr(
                                        tracked_downloads::Column::UpdatedAt,
                                        sea_orm::sea_query::Expr::value(heartbeat_now),
                                    )
                                    .filter(tracked_downloads::Column::Id.eq(td_id_raw))
                                    .filter(
                                        tracked_downloads::Column::State
                                            .eq(importing_state.as_str()),
                                    )
                                    .exec(tx)
                                    .await?;
                                Ok::<_, CoreError>(())
                            })
                        })
                        .await;
                }
                Err(e) => {
                    if !is_corrupt_media_import_error(&e) {
                        all_corrupt_media_errors = false;
                    }
                    let name = video_path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("file");
                    import_errors.push(format!("{name}: {}", redact_urls_in_text(&e.to_string())));
                    let td_id_raw = td.id;
                    let heartbeat_now = Utc::now().fixed_offset();
                    let _ = self
                        .db
                        .write_tx(|tx| {
                            Box::pin(async move {
                                tracked_downloads::Entity::update_many()
                                    .col_expr(
                                        tracked_downloads::Column::UpdatedAt,
                                        sea_orm::sea_query::Expr::value(heartbeat_now),
                                    )
                                    .filter(tracked_downloads::Column::Id.eq(td_id_raw))
                                    .filter(
                                        tracked_downloads::Column::State
                                            .eq(importing_state.as_str()),
                                    )
                                    .exec(tx)
                                    .await?;
                                Ok::<_, CoreError>(())
                            })
                        })
                        .await;
                }
            }
        }

        if !import_errors.is_empty() {
            if imported_count == 0 && all_corrupt_media_errors {
                let failed = importing_state
                    .transition(DownloadEvent::DownloadFailed)
                    .unwrap_or(DownloadState::Failed);
                let msg = format!(
                    "Rejected corrupt or unplayable media file: {}",
                    import_errors.join("; ")
                );
                tracing::warn!(
                    tracked_download_id = td.id,
                    release_title = %td.release_title,
                    errors = %import_errors.join("; "),
                    "CDH auto-failing corrupt/unplayable download for blocklist and fallback search"
                );
                if self
                    .fail_and_blocklist_tracked(
                        td,
                        importing_state,
                        client_row,
                        failed,
                        &msg,
                        ActivityEventType::ImportFailed,
                        auto_cfg.auto_blocklist_on_failure,
                    )
                    .await?
                {
                    summary.failed += 1;
                    if !media_cfg.read_only_mode
                        && client_row.remove_failed
                        && !self
                            .has_non_terminal_sibling_for_external_id(td.id, client_row.id, ext_id)
                            .await
                            .unwrap_or(true)
                        && let Ok(adapter) = self.build_client_adapter(client_row)
                    {
                        let _ = adapter.remove(&live.external_id, true).await;
                    }
                    self.try_trigger_fallback_search(td, td_eps).await;
                }
                return Ok(());
            }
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

        let cross_seed_event = if protocol == DownloadProtocol::Torrent
            && auto_cfg
                .cross_seed_webhook_url
                .as_deref()
                .map(str::trim)
                .is_some_and(|u| !u.is_empty())
        {
            Some(OutboxEventInput {
                topic: OUTBOX_TOPIC_CROSS_SEED_WEBHOOK.to_string(),
                dedup_key: Some(format!("cross_seed:{}:{ext_id}", td.id)),
                payload: json!({
                    "info_hash": ext_id,
                    "path": output_path.to_string_lossy().to_string(),
                }),
            })
        } else {
            None
        };

        // Commit the CAS state transition and Cross-Seed outbox event atomically BEFORE removing
        // from the download client, so a lost CAS race never deletes client data and Cross-Seed
        // notification is never dropped silently.
        if let Ok(final_state) = importing_state.transition(event)
            && self
                .transition_simple_with_outbox(
                    td.id,
                    importing_state,
                    final_state,
                    Some(msg),
                    Some(Utc::now()),
                    cross_seed_event,
                )
                .await?
        {
            summary.imported += 1;
            if should_remove_now && !any_already_in_place {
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
                    && let Err(err) = adapter.remove(&live.external_id, true).await
                {
                    tracing::warn!(
                        tracked_download_id = td.id,
                        client_name = %client_row.name,
                        error = %redact_urls_in_text(&err.to_string()),
                        "CDH failed to remove completed download from client after DB commit"
                    );
                    if protocol == DownloadProtocol::Torrent {
                        let _ = self
                            .transition_simple(
                                td.id,
                                final_state,
                                DownloadState::ImportedSeeding,
                                Some("Imported; client cleanup pending retry"),
                                None,
                            )
                            .await;
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) async fn has_non_terminal_sibling_for_external_id(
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
        self.transition_simple_with_outbox(
            td_id,
            expected_state,
            next_state,
            status_message,
            imported_at,
            None,
        )
        .await
    }

    async fn transition_simple_with_outbox(
        &self,
        td_id: i64,
        expected_state: DownloadState,
        next_state: DownloadState,
        status_message: Option<&str>,
        imported_at: Option<chrono::DateTime<Utc>>,
        outbox_event: Option<OutboxEventInput>,
    ) -> Result<bool, CoreError> {
        let now = Utc::now().fixed_offset();
        let release_claim = !next_state.holds_active_claim();
        let msg = status_message.map(str::to_string);
        self.db
            .write_tx(|tx| {
                let msg = msg.clone();
                let outbox_event = outbox_event.clone();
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
                    if let Some(ev) = outbox_event {
                        OutboxDispatcher::enqueue_in_tx(tx, ev).await?;
                    }
                    Ok::<_, CoreError>(true)
                })
            })
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn fail_and_blocklist_tracked(
        &self,
        td: &tracked_downloads::Model,
        expected_state: DownloadState,
        client_row: &download_clients::Model,
        next_state: DownloadState,
        reason: &str,
        history_event: ActivityEventType,
        auto_blocklist: bool,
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

                        if auto_blocklist {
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
                        }

                        activity_history::ActiveModel {
                            event_type: Set(history_event.as_str().to_string()),
                            media_item_id: Set(row.media_item_id),
                            version_target_id: Set(row.version_target_id),
                            episode_id: Set(None),
                            tracked_download_id: Set(Some(td_id)),
                            source_title: Set(row.release_title.clone()),
                            quality: Set(row.quality.clone()),
                            custom_format_score: Set(row.custom_format_score),
                            protocol: Set(Some(row.protocol.clone())),
                            indexer_name: Set(row.indexer_name.clone()),
                            download_client_name: Set(Some(client_name.clone())),
                            details_json: Set(json!({ "reason": reason_owned }).to_string()),
                            created_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;

                        if next_state == DownloadState::Failed {
                            OutboxDispatcher::enqueue_in_tx(
                                tx,
                                OutboxEventInput {
                                    topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                                    dedup_key: Some(format!("download_failed:{td_id}")),
                                    payload: json!({
                                        "event": "download_failed",
                                        "media_item_id": row.media_item_id.map(MediaItemId::new),
                                        "version_target_id": row.version_target_id.map(VersionTargetId::new),
                                        "tracked_download_id": TrackedDownloadId::new(td_id),
                                        "title": row.release_title,
                                        "release_title": row.release_title,
                                        "quality": row.quality,
                                        "protocol": row.protocol,
                                        "indexer": row.indexer_name,
                                        "client": client_name,
                                        "message": format!("Download failed ({}): {}", row.release_title, reason_owned),
                                        "reason": reason_owned,
                                    }),
                                },
                            )
                            .await?;
                        }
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

    /// Waits up to `UNPACK_WAIT_WINDOW_MINS` (45m) while active unpack markers exist without
    /// incrementing `retry_count`. On first detection, stamps `status_message` and `updated_at`
    /// once; on subsequent cycles, preserves `updated_at` so elapsed time measures from the
    /// first-seen unpack timestamp, escalating to `NeedsManualImport` only once 45m elapse.
    async fn record_unpack_wait(
        &self,
        td: &tracked_downloads::Model,
        cur_state: DownloadState,
        summary: &mut CdhCycleSummary,
    ) -> Result<bool, CoreError> {
        let already_waiting = td
            .status_message
            .as_deref()
            .is_some_and(|m| m.starts_with(UNPACK_WAIT_STATUS_PREFIX));

        if !already_waiting {
            let td_id = td.id;
            let now = Utc::now().fixed_offset();
            let updated = self
                .db
                .write_tx(|tx| {
                    Box::pin(async move {
                        let res = tracked_downloads::Entity::update_many()
                            .col_expr(
                                tracked_downloads::Column::StatusMessage,
                                sea_orm::sea_query::Expr::value(UNPACK_WAIT_STATUS_PREFIX),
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
                .await?;
            return Ok(updated);
        }

        let elapsed = Utc::now() - td.updated_at.with_timezone(&Utc);
        if elapsed < Duration::minutes(UNPACK_WAIT_WINDOW_MINS) {
            return Ok(false);
        }

        let Ok(next_state) = cur_state.transition(DownloadEvent::ImportNeedsManual) else {
            return Ok(false);
        };
        let timeout_msg = format!(
            "Download remained unpacking or writing partial files for over {UNPACK_WAIT_WINDOW_MINS} minutes"
        );
        let transitioned = self
            .transition_simple(td.id, cur_state, next_state, Some(&timeout_msg), None)
            .await?;
        if transitioned {
            summary.needs_manual += 1;
        }
        Ok(transitioned)
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_packed_archive_only(
        &self,
        td: &tracked_downloads::Model,
        cur_state: DownloadState,
        client_row: &download_clients::Model,
        ext_id: &str,
        live: &QueueItem,
        td_eps: &[EpisodeId],
        media_cfg: &MediaManagementConfig,
        auto_cfg: &AutomationSettings,
        block_packed_archives: bool,
        wait_mins: i64,
        summary: &mut CdhCycleSummary,
    ) -> Result<bool, CoreError> {
        if wait_mins > 0 {
            let already_waiting = td
                .status_message
                .as_deref()
                .is_some_and(|m| m.starts_with(PACKED_ARCHIVE_WAIT_STATUS_PREFIX));
            if !already_waiting {
                let td_id = td.id;
                let now = Utc::now().fixed_offset();
                let wait_msg = format!(
                    "{PACKED_ARCHIVE_WAIT_STATUS_PREFIX} (waiting up to {wait_mins}m for unpacker)"
                );
                let updated = self
                    .db
                    .write_tx(|tx| {
                        let wait_msg = wait_msg.clone();
                        Box::pin(async move {
                            let res = tracked_downloads::Entity::update_many()
                                .col_expr(
                                    tracked_downloads::Column::StatusMessage,
                                    sea_orm::sea_query::Expr::value(wait_msg),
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
                    .await?;
                return Ok(updated);
            }

            let elapsed = Utc::now() - td.updated_at.with_timezone(&Utc);
            if elapsed < Duration::minutes(wait_mins) {
                return Ok(false);
            }
        }

        if block_packed_archives {
            let failed = cur_state
                .transition(DownloadEvent::DownloadFailed)
                .unwrap_or(DownloadState::Failed);
            let msg = if wait_mins > 0 {
                format!(
                    "Blocked by download hygiene policy: packed archives remained unextracted after {wait_mins}m"
                )
            } else {
                "Blocked by download hygiene policy: packed archives are disallowed".to_string()
            };
            let transitioned = self
                .fail_and_blocklist_tracked(
                    td,
                    cur_state,
                    client_row,
                    failed,
                    &msg,
                    ActivityEventType::ImportFailed,
                    auto_cfg.auto_blocklist_on_failure,
                )
                .await?;
            if transitioned {
                summary.failed += 1;
                if !media_cfg.read_only_mode
                    && client_row.remove_failed
                    && !self
                        .has_non_terminal_sibling_for_external_id(td.id, client_row.id, ext_id)
                        .await
                        .unwrap_or(true)
                    && let Ok(adapter) = self.build_client_adapter(client_row)
                {
                    let _ = adapter.remove(&live.external_id, true).await;
                }
                self.try_trigger_fallback_search(td, td_eps).await;
            }
            return Ok(transitioned);
        }

        let Ok(next_state) = cur_state.transition(DownloadEvent::ImportNeedsManual) else {
            return Ok(false);
        };
        let timeout_msg = if wait_mins > 0 {
            format!(
                "Download contains packed archives that remained unextracted after {wait_mins}m (verify Unpackerr or archive password)"
            )
        } else {
            "Download contains packed archives awaiting extraction".to_string()
        };
        let transitioned = self
            .transition_simple(td.id, cur_state, next_state, Some(&timeout_msg), None)
            .await?;
        if transitioned {
            summary.needs_manual += 1;
        }
        Ok(transitioned)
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
        } else if td_eps.len() > 1 {
            let ep_ids: Vec<i64> = td_eps.iter().map(|e| e.as_i64()).collect();
            let mut seasons: HashSet<i32> = HashSet::new();
            let mut query_ok = true;
            for chunk in ep_ids.chunks(500) {
                match episodes::Entity::find()
                    .filter(episodes::Column::Id.is_in(chunk.to_vec()))
                    .all(self.db.read().conn())
                    .await
                {
                    Ok(rows) => {
                        for ep in rows {
                            seasons.insert(ep.season_number);
                        }
                    }
                    Err(_) => {
                        query_ok = false;
                        break;
                    }
                }
            }
            if query_ok && seasons.len() == 1 {
                (seasons.into_iter().next(), None)
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };

        let fallback_started_at = Utc::now().fixed_offset();
        match self
            .auto_search_and_grab_detailed(VersionTargetId::new(target_id), season, episode)
            .await
        {
            Ok(outcome) if outcome.grabbed > 0 || outcome.delayed > 0 => {
                let mark_now = Utc::now().fixed_offset();
                let grabbed = outcome.grabbed;
                let delayed = outcome.delayed;
                let _ = self
                    .db
                    .write_tx(|tx| {
                        Box::pin(async move {
                            if grabbed > 0 {
                                tracked_downloads::Entity::update_many()
                                    .col_expr(
                                        tracked_downloads::Column::FallbackTriggered,
                                        sea_orm::sea_query::Expr::value(true),
                                    )
                                    .col_expr(
                                        tracked_downloads::Column::UpdatedAt,
                                        sea_orm::sea_query::Expr::value(mark_now),
                                    )
                                    .filter(
                                        tracked_downloads::Column::VersionTargetId.eq(target_id),
                                    )
                                    .filter(tracked_downloads::Column::Id.gt(td_id))
                                    .filter(
                                        tracked_downloads::Column::State
                                            .is_not_in(["imported", "failed", "removed"]),
                                    )
                                    .exec(tx)
                                    .await?;
                            }
                            if delayed > 0 {
                                pending_delayed_grabs::Entity::update_many()
                                    .col_expr(
                                        pending_delayed_grabs::Column::FallbackTriggered,
                                        sea_orm::sea_query::Expr::value(true),
                                    )
                                    .col_expr(
                                        pending_delayed_grabs::Column::UpdatedAt,
                                        sea_orm::sea_query::Expr::value(mark_now),
                                    )
                                    .filter(
                                        pending_delayed_grabs::Column::VersionTargetId
                                            .eq(target_id),
                                    )
                                    .filter(
                                        pending_delayed_grabs::Column::CreatedAt
                                            .gte(fallback_started_at),
                                    )
                                    .filter(
                                        pending_delayed_grabs::Column::FallbackTriggered.eq(false),
                                    )
                                    .exec(tx)
                                    .await?;
                            }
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

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;

    use chrono::{Duration, Utc};
    use marquee_db::DbPools;
    use marquee_db::entities::{
        active_download_claims, delay_profiles, download_clients, episodes, indexers, libraries,
        media_items, outbox_events, pending_delayed_grabs, root_folders, seasons,
        tracked_download_episodes, tracked_downloads, version_targets,
    };
    use marquee_domain::naming::MediaManagementConfig;
    use marquee_domain::{
        DownloadClientType, DownloadProtocol, DownloadState, EpisodeId, TrackedDownloadId,
        VersionTargetId,
    };
    use marquee_integrations::downloads::QueueItem;
    use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
    use serde_json::json;
    use tokio_util::sync::CancellationToken;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::{
        BLACKHOLE_VANISH_GRACE_SECS, DEFAULT_VANISH_GRACE_SECS, SlowOrStalledReason,
        classify_slow_or_stalled, find_live_item, find_matching_external_id_candidates,
        has_recovered_from_stall, is_corrupt_media_import_error, is_download_stalled,
        vanish_grace_seconds,
    };
    use crate::media_fs::{
        OUTBOX_TOPIC_CROSS_SEED_WEBHOOK, OUTBOX_TOPIC_MEDIA_SERVER_REFRESH,
        OUTBOX_TOPIC_NOTIFICATION_DISPATCH,
    };
    use crate::{AppRuntime, SecretKey};

    fn make_queue_item(
        client_id: &str,
        client_type: DownloadClientType,
        external_id: &str,
        title: &str,
        status: &str,
    ) -> QueueItem {
        QueueItem {
            client_id: client_id.to_string(),
            client_name: format!("Client {client_id}"),
            client_type,
            protocol: DownloadProtocol::Torrent,
            external_id: external_id.to_string(),
            title: title.to_string(),
            category: Some("movies".to_string()),
            labels: Vec::new(),
            status: status.to_string(),
            status_detail: None,
            size_bytes: 1_000_000,
            remaining_bytes: 1_000_000,
            progress_pct: 0.0,
            download_speed_bps: 0,
            eta_seconds: None,
            seed_ratio: None,
            seed_time_secs: None,
            is_metadata_stalled: false,
            is_stalled: false,
            seeder_count: Some(0),
            remote_output_path: None,
            mapped_output_path: None,
            error_message: None,
        }
    }

    #[test]
    fn stalled_detection_never_marks_queued_downloads_stalled() {
        let mut queued = make_queue_item(
            "1",
            DownloadClientType::Qbittorrent,
            "hash1",
            "Queued.Movie.2025",
            "queued",
        );
        queued.seeder_count = Some(0);
        queued.is_stalled = true;
        assert!(!is_download_stalled("queued", &queued));
        assert!(!is_download_stalled("paused", &queued));
        assert!(!is_download_stalled("verifying", &queued));
        assert!(!is_download_stalled("unpacking", &queued));

        let mut dl_stalled = make_queue_item(
            "1",
            DownloadClientType::Qbittorrent,
            "hash2",
            "Stalled.Movie.2025",
            "downloading",
        );
        dl_stalled.is_stalled = true;
        dl_stalled.seeder_count = Some(5);
        assert!(is_download_stalled("downloading", &dl_stalled));

        let mut dl_zero_seeds = make_queue_item(
            "1",
            DownloadClientType::Qbittorrent,
            "hash3",
            "NoSeeds.Movie.2025",
            "downloading",
        );
        dl_zero_seeds.is_stalled = false;
        dl_zero_seeds.seeder_count = Some(0);
        assert!(is_download_stalled("downloading", &dl_zero_seeds));

        dl_zero_seeds.download_speed_bps = 1024;
        assert!(!is_download_stalled("downloading", &dl_zero_seeds));
    }

    #[test]
    fn slow_stalled_classifier_hysteresis_eta_and_progress_guard() {
        let mut cfg = crate::settings::AutomationSettings {
            stalled_cleanup_enabled: true,
            min_download_speed_kbps: 50, // 50 KiB/s
            max_download_eta_hours: 24,
            stalled_max_progress_pct: 90,
            ..Default::default()
        };

        let mut item = make_queue_item(
            "1",
            DownloadClientType::Qbittorrent,
            "hash_slow",
            "Slow.Movie.2026",
            "downloading",
        );
        item.progress_pct = 20.0;
        item.seeder_count = Some(3);

        // Below speed floor -> SlowSpeed
        item.download_speed_bps = 10 * 1024;
        assert_eq!(
            classify_slow_or_stalled("downloading", &item, &cfg),
            Some(SlowOrStalledReason::SlowSpeed)
        );
        assert!(!has_recovered_from_stall("downloading", &item, &cfg));

        // Above speed floor, but ETA > 24h -> ExcessiveEta
        item.download_speed_bps = 80 * 1024;
        item.eta_seconds = Some(30 * 3600);
        assert_eq!(
            classify_slow_or_stalled("downloading", &item, &cfg),
            Some(SlowOrStalledReason::ExcessiveEta)
        );
        assert!(!has_recovered_from_stall("downloading", &item, &cfg));

        // Healthy speed + ETA -> recovered
        item.eta_seconds = Some(2 * 3600);
        assert_eq!(classify_slow_or_stalled("downloading", &item, &cfg), None);
        assert!(has_recovered_from_stall("downloading", &item, &cfg));

        // Hysteresis when min_download_speed_kbps == 0: 2 KB/s blip does NOT clear stall timer,
        // while 32 KB/s genuine recovery DOES clear it.
        cfg.min_download_speed_kbps = 0;
        cfg.max_download_eta_hours = 0;
        item.download_speed_bps = 2 * 1024;
        assert!(!has_recovered_from_stall("downloading", &item, &cfg));
        item.download_speed_bps = 32 * 1024;
        assert!(has_recovered_from_stall("downloading", &item, &cfg));

        // Progress guard (>= 90%): protects nearly-complete / private-tracker H&R torrents.
        item.download_speed_bps = 0;
        item.is_stalled = true;
        item.progress_pct = 92.0;
        assert_eq!(classify_slow_or_stalled("downloading", &item, &cfg), None);
        assert!(has_recovered_from_stall("downloading", &item, &cfg));
    }

    #[test]
    fn corrupt_media_error_classifier_targets_ffprobe_and_zero_byte_rejections_only() {
        assert!(is_corrupt_media_import_error(&crate::CoreError::validation(
            "Source file '/dl/fake.mkv': failed ffprobe media verification (corrupt, truncated, or unplayable video)",
            Some("source_path")
        )));
        assert!(is_corrupt_media_import_error(&crate::CoreError::validation(
            "Source file '/dl/empty.mkv' is 0 bytes",
            Some("source_path")
        )));
        assert!(!is_corrupt_media_import_error(&crate::CoreError::validation(
            "Insufficient free disk space on destination",
            Some("destination")
        )));
    }

    #[test]
    fn blackhole_vanish_grace_and_single_file_stem_lookup() {
        assert_eq!(
            vanish_grace_seconds(Some(DownloadClientType::TorrentBlackhole)),
            BLACKHOLE_VANISH_GRACE_SECS
        );
        assert_eq!(
            vanish_grace_seconds(Some(DownloadClientType::UsenetBlackhole)),
            BLACKHOLE_VANISH_GRACE_SECS
        );
        assert_eq!(
            vanish_grace_seconds(Some(DownloadClientType::Qbittorrent)),
            DEFAULT_VANISH_GRACE_SECS
        );

        let mut live_items = HashMap::new();
        live_items.insert(
            (10, "movie.2025.mkv".to_string()),
            make_queue_item(
                "10",
                DownloadClientType::TorrentBlackhole,
                "Movie.2025.mkv",
                "Movie.2025.mkv",
                "completed",
            ),
        );
        // Blackhole single-file output matches tracked stem `Movie.2025` and exact filename.
        assert!(find_live_item(&live_items, 10, "Movie.2025", true).is_some());
        assert!(find_live_item(&live_items, 10, "Movie.2025.mkv", true).is_some());
        // Different client id must never match.
        assert!(find_live_item(&live_items, 11, "Movie.2025", true).is_none());
        // Non-blackhole clients require exact external_id match.
        assert!(find_live_item(&live_items, 10, "Movie.2025", false).is_none());
    }

    #[test]
    fn find_matching_external_id_candidates_filters_strictly_by_client_id() {
        let mut live_items = HashMap::new();
        live_items.insert(
            (1, "hash_client_1".to_string()),
            make_queue_item(
                "1",
                DownloadClientType::Qbittorrent,
                "hash_client_1",
                "Shared.Release.2025.1080p",
                "downloading",
            ),
        );
        live_items.insert(
            (2, "hash_client_2".to_string()),
            make_queue_item(
                "2",
                DownloadClientType::Qbittorrent,
                "hash_client_2",
                "Shared.Release.2025.1080p",
                "downloading",
            ),
        );

        let claimed = HashSet::new();
        let c1 = find_matching_external_id_candidates(
            1,
            "Shared.Release.2025.1080p",
            Some("movies"),
            &live_items,
            &claimed,
        );
        assert_eq!(c1.len(), 1);
        assert_eq!(c1[0].external_id, "hash_client_1");

        let c3 = find_matching_external_id_candidates(
            3,
            "Shared.Release.2025.1080p",
            Some("movies"),
            &live_items,
            &claimed,
        );
        assert!(c3.is_empty());
    }

    async fn setup_test_runtime(name: &str) -> (tempfile::TempDir, AppRuntime) {
        let dir = tempfile::TempDir::new().unwrap();
        let db_url = format!("sqlite://{}?mode=rwc", dir.path().join(name).display());
        let db = DbPools::connect_and_migrate(&db_url).await.unwrap();
        let rt = AppRuntime::new(db, Arc::new(SecretKey::ephemeral_for_tests()));
        let mut media_cfg = MediaManagementConfig::preset_trash();
        media_cfg.use_ffprobe = false;
        rt.importer
            .update_media_management_config(media_cfg)
            .await
            .unwrap();
        (dir, rt)
    }

    #[tokio::test]
    async fn stalled_cleanup_respects_remove_failed_false_and_enqueues_download_failed_notification()
    {
        let (_dir, rt) = setup_test_runtime("stalled_remove_failed.db").await;
        let mut auto_cfg = rt.settings.get_automation().await.unwrap();
        auto_cfg.stalled_cleanup_enabled = true;
        auto_cfg.max_stalled_mins = 10;
        rt.settings.update_automation(auto_cfg).await.unwrap();

        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {
                    "hash": "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
                    "name": "Stalled.Movie.2025.1080p",
                    "category": "movies",
                    "tags": "",
                    "state": "stalledDL",
                    "size": 1000,
                    "amount_left": 1000,
                    "progress": 0.0,
                    "dlspeed": 0,
                    "eta": 8640000,
                    "num_seeds": 0,
                    "num_complete": 0,
                    "content_path": "/dl/Stalled.Movie.2025.1080p",
                    "save_path": "/dl"
                },
                {
                    "hash": "cafebabecafebabecafebabecafebabecafebabe",
                    "name": "Queued.Healthy.2025.1080p",
                    "category": "movies",
                    "tags": "",
                    "state": "queuedDL",
                    "size": 1000,
                    "amount_left": 1000,
                    "progress": 0.0,
                    "dlspeed": 0,
                    "eta": 8640000,
                    "num_seeds": 0,
                    "num_complete": 0,
                    "content_path": "/dl/Queued.Healthy.2025.1080p",
                    "save_path": "/dl"
                }
            ])))
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/files"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&srv)
            .await;
        // remove_failed = false -> /api/v2/torrents/delete MUST NOT be called!
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/delete"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
            .expect(0)
            .mount(&srv)
            .await;

        let now = Utc::now().fixed_offset();
        let old_stalled = (Utc::now() - Duration::minutes(30)).fixed_offset();
        let uri = srv.uri();
        let (stalled_td_id, queued_td_id) = rt
            .db
            .write_tx(|tx| {
                let uri = uri.clone();
                Box::pin(async move {
                    let client = download_clients::ActiveModel {
                        name: Set("qBit NoRemove".to_string()),
                        client_type: Set("qbittorrent".to_string()),
                        protocol: Set("torrent".to_string()),
                        base_url: Set(uri),
                        priority: Set(1),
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

                    let td_stalled = tracked_downloads::ActiveModel {
                        client_id: Set(Some(client.id)),
                        external_id: Set(Some(
                            "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef".to_string(),
                        )),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Stalled.Movie.2025.1080p".to_string()),
                        state: Set(DownloadState::Downloading.as_str().to_string()),
                        stalled_since: Set(Some(old_stalled)),
                        files_checked: Set(true),
                        grabbed_at: Set(old_stalled),
                        updated_at: Set(old_stalled),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    let td_queued = tracked_downloads::ActiveModel {
                        client_id: Set(Some(client.id)),
                        external_id: Set(Some(
                            "cafebabecafebabecafebabecafebabecafebabe".to_string(),
                        )),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Queued.Healthy.2025.1080p".to_string()),
                        state: Set(DownloadState::Queued.as_str().to_string()),
                        stalled_since: Set(Some(old_stalled)),
                        files_checked: Set(true),
                        grabbed_at: Set(old_stalled),
                        updated_at: Set(old_stalled),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    Ok::<_, crate::error::CoreError>((td_stalled.id, td_queued.id))
                })
            })
            .await
            .unwrap();

        let summary = rt
            .acquisition
            .process_completed_downloads(CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(summary.failed, 1);

        let stalled_after = tracked_downloads::Entity::find_by_id(stalled_td_id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stalled_after.state, DownloadState::Failed.as_str());

        // Queued download must remain Queued and have stalled_since cleared!
        let queued_after = tracked_downloads::Entity::find_by_id(queued_td_id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(queued_after.state, DownloadState::Queued.as_str());
        assert_eq!(queued_after.stalled_since, None);

        // Verify download_failed notification outbox event was enqueued transactionally.
        let notifs = outbox_events::Entity::find()
            .filter(outbox_events::Column::Topic.eq(OUTBOX_TOPIC_NOTIFICATION_DISPATCH))
            .all(rt.db.read().conn())
            .await
            .unwrap();
        assert_eq!(notifs.len(), 1);
        let payload: serde_json::Value = serde_json::from_str(&notifs[0].payload_json).unwrap();
        assert_eq!(payload["event"], "download_failed");
        assert_eq!(payload["tracked_download_id"], stalled_td_id.to_string());
    }

    #[tokio::test]
    async fn blackhole_cdh_does_not_vanish_after_5m_and_imports_single_file_by_stem() {
        let (dir, rt) = setup_test_runtime("blackhole_cdh.db").await;
        let lib_root = dir.path().join("movies_lib");
        let watch_dir = dir.path().join("bh_watch");
        let completed_dir = dir.path().join("bh_completed");
        std::fs::create_dir_all(&lib_root).unwrap();
        std::fs::create_dir_all(&watch_dir).unwrap();
        std::fs::create_dir_all(&completed_dir).unwrap();

        let now = Utc::now().fixed_offset();
        let ten_mins_ago = (Utc::now() - Duration::minutes(10)).fixed_offset();
        let lib_root_str = lib_root.to_string_lossy().to_string();
        let watch_str = watch_dir.to_string_lossy().to_string();
        let completed_str = completed_dir.to_string_lossy().to_string();

        let td_id = rt
            .db
            .write_tx(|tx| {
                let lib_root_str = lib_root_str.clone();
                let watch_str = watch_str.clone();
                let completed_str = completed_str.clone();
                Box::pin(async move {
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
                    let media = media_items::ActiveModel {
                        media_type: Set("movie".to_string()),
                        title: Set("Inception".to_string()),
                        sort_title: Set("inception".to_string()),
                        year: Set(Some(2010)),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let target = version_targets::ActiveModel {
                        media_item_id: Set(media.id),
                        library_id: Set(lib.id),
                        root_folder_id: Set(rf.id),
                        label: Set("Default".to_string()),
                        folder_path: Set("Inception (2010)".to_string()),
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
                        base_url: Set(watch_str),
                        seed_relocate_path: Set(Some(completed_str)),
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
                        version_target_id: Set(Some(target.id)),
                        client_id: Set(Some(client.id)),
                        external_id: Set(Some("Inception.2010.1080p.BluRay".to_string())),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Inception.2010.1080p.BluRay".to_string()),
                        state: Set(DownloadState::Queued.as_str().to_string()),
                        grabbed_at: Set(ten_mins_ago),
                        updated_at: Set(ten_mins_ago),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<_, crate::error::CoreError>(td.id)
                })
            })
            .await
            .unwrap();

        // Cycle 1: completed folder is empty after 10 minutes (>300s) -> Blackhole MUST NOT mark Removed!
        let s1 = rt
            .acquisition
            .process_completed_downloads(CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(s1.removed, 0);
        let after1 = tracked_downloads::Entity::find_by_id(td_id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after1.state, DownloadState::Queued.as_str());

        // Cycle 2: External client drops single-file output `Inception.2010.1080p.BluRay.mkv`.
        std::fs::write(
            completed_dir.join("Inception.2010.1080p.BluRay.mkv"),
            b"inception-video",
        )
        .unwrap();
        let s2 = rt
            .acquisition
            .process_completed_downloads(CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(s2.imported, 1);
        let after2 = tracked_downloads::Entity::find_by_id(td_id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after2.state, DownloadState::Imported.as_str());
    }

    #[tokio::test]
    async fn partial_season_pack_import_failure_releases_succeeded_episode_claims_for_manual_import()
    {
        let (dir, rt) = setup_test_runtime("partial_pack_claims.db").await;
        let lib_root = dir.path().join("tv_lib");
        let watch_dir = dir.path().join("bh_watch");
        let completed_dir = dir.path().join("bh_completed");
        let pack_dir = completed_dir.join("Show.S01.1080p");
        std::fs::create_dir_all(&lib_root).unwrap();
        std::fs::create_dir_all(&watch_dir).unwrap();
        std::fs::create_dir_all(&pack_dir).unwrap();

        let e01_src = pack_dir.join("Show.S01E01.1080p.WEB-DL.mkv");
        let e02_src = pack_dir.join("Show.S02E01.1080p.WEB-DL.mkv");
        std::fs::write(&e01_src, b"ep1-bytes").unwrap();
        std::fs::write(&e02_src, b"ep2-bytes").unwrap();

        // Configure deterministic naming and block Season 02 directory creation with a regular file
        // so S01E01 imports cleanly while S02E01 fails inside `import_file`.
        let mut media_cfg = MediaManagementConfig::preset_trash();
        media_cfg.use_ffprobe = false;
        media_cfg.series_folder_format = "{Series Title}".to_string();
        media_cfg.season_folder_format = "Season {Season:00}".to_string();
        media_cfg.standard_episode_format = "S{Season:00}E{Episode:00}".to_string();
        rt.importer
            .update_media_management_config(media_cfg)
            .await
            .unwrap();

        let show_dir = lib_root.join("Show");
        std::fs::create_dir_all(&show_dir).unwrap();
        let blocking_season_file = show_dir.join("Season 02");
        std::fs::write(&blocking_season_file, b"not-a-directory").unwrap();

        let now = Utc::now().fixed_offset();
        let lib_root_str = lib_root.to_string_lossy().to_string();
        let watch_str = watch_dir.to_string_lossy().to_string();
        let completed_str = completed_dir.to_string_lossy().to_string();

        let (td_id, target_id, ep1_id, ep2_id) = rt
            .db
            .write_tx(|tx| {
                let lib_root_str = lib_root_str.clone();
                let watch_str = watch_str.clone();
                let completed_str = completed_str.clone();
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
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let season1 = seasons::ActiveModel {
                        media_item_id: Set(media.id),
                        season_number: Set(1),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let season2 = seasons::ActiveModel {
                        media_item_id: Set(media.id),
                        season_number: Set(2),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let ep1 = episodes::ActiveModel {
                        media_item_id: Set(media.id),
                        season_id: Set(season1.id),
                        season_number: Set(1),
                        episode_number: Set(1),
                        title: Set(Some("Ep 1".to_string())),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let ep2 = episodes::ActiveModel {
                        media_item_id: Set(media.id),
                        season_id: Set(season2.id),
                        season_number: Set(2),
                        episode_number: Set(1),
                        title: Set(Some("Ep 2".to_string())),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let target = version_targets::ActiveModel {
                        media_item_id: Set(media.id),
                        library_id: Set(lib.id),
                        root_folder_id: Set(rf.id),
                        label: Set("Default".to_string()),
                        folder_path: Set("Show".to_string()),
                        monitored: Set(true),
                        use_season_folders: Set(true),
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
                        base_url: Set(watch_str),
                        seed_relocate_path: Set(Some(completed_str)),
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
                        version_target_id: Set(Some(target.id)),
                        client_id: Set(Some(client.id)),
                        external_id: Set(Some("Show.S01.1080p".to_string())),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Show.S01.1080p".to_string()),
                        state: Set(DownloadState::Queued.as_str().to_string()),
                        grabbed_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    for eid in [ep1.id, ep2.id] {
                        tracked_download_episodes::ActiveModel {
                            tracked_download_id: Set(td.id),
                            episode_id: Set(eid),
                        }
                        .insert(tx)
                        .await?;
                        active_download_claims::ActiveModel {
                            claim_key: Set(format!("target:{}:ep:{eid}", target.id)),
                            tracked_download_id: Set(td.id),
                            created_at: Set(now),
                        }
                        .insert(tx)
                        .await?;
                    }
                    Ok::<_, crate::error::CoreError>((td.id, target.id, ep1.id, ep2.id))
                })
            })
            .await
            .unwrap();

        let summary = rt
            .acquisition
            .process_completed_downloads(CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(summary.needs_manual, 1);

        // E01 succeeded, so ONLY E02's claim must remain!
        let remaining_claims = active_download_claims::Entity::find()
            .filter(active_download_claims::Column::TrackedDownloadId.eq(td_id))
            .all(rt.db.read().conn())
            .await
            .unwrap();
        assert_eq!(remaining_claims.len(), 1);
        assert_eq!(
            remaining_claims[0].claim_key,
            format!("target:{target_id}:ep:{ep2_id}")
        );
        assert_ne!(
            remaining_claims[0].claim_key,
            format!("target:{target_id}:ep:{ep1_id}")
        );

        // Remove the blocking Season 02 file and manually import E02 -> must finish cleanly to Imported!
        std::fs::remove_file(&blocking_season_file).unwrap();
        rt.acquisition
            .manual_import_tracked_download(
                TrackedDownloadId::new(td_id),
                e02_src,
                VersionTargetId::new(target_id),
                vec![EpisodeId::new(ep2_id)],
            )
            .await
            .unwrap();

        let td_after = tracked_downloads::Entity::find_by_id(td_id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(td_after.state, DownloadState::Imported.as_str());
    }

    #[tokio::test]
    async fn completed_torrent_import_enqueues_single_cross_seed_with_info_hash_and_upgrade_refresh_event()
    {
        let (dir, rt) = setup_test_runtime("cross_seed_and_upgrade.db").await;
        let mut auto_cfg = rt.settings.get_automation().await.unwrap();
        auto_cfg.cross_seed_webhook_url = Some("http://127.0.0.1:2468/api/webhook".to_string());
        rt.settings.update_automation(auto_cfg).await.unwrap();

        let lib_root = dir.path().join("movies_lib");
        let dl_dir = dir.path().join("dl_movie");
        std::fs::create_dir_all(&lib_root).unwrap();
        std::fs::create_dir_all(&dl_dir).unwrap();
        let src_v1 = dl_dir.join("Matrix.1999.720p.WEB-DL.mkv");
        let src_v2 = dl_dir.join("Matrix.1999.2160p.REMUX.mkv");
        std::fs::write(&src_v1, b"v1-bytes").unwrap();
        std::fs::write(&src_v2, b"v2-bytes").unwrap();

        let srv = MockServer::start().await;
        let v2_str = src_v2.to_string_lossy().to_string();
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {
                    "hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "name": "Matrix.1999.2160p.REMUX",
                    "category": "movies",
                    "tags": "",
                    "state": "stoppedUP",
                    "size": 1000,
                    "amount_left": 0,
                    "progress": 1.0,
                    "dlspeed": 0,
                    "eta": 0,
                    "ratio": 2.0,
                    "seeding_time": 3600,
                    "num_seeds": 10,
                    "num_complete": 10,
                    "content_path": v2_str,
                    "save_path": dl_dir.to_string_lossy().to_string()
                }
            ])))
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/files"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&srv)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/delete"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
            .expect(1)
            .mount(&srv)
            .await;

        let now = Utc::now().fixed_offset();
        let lib_root_str = lib_root.to_string_lossy().to_string();
        let uri = srv.uri();
        let (target_id, td_id) = rt
            .db
            .write_tx(|tx| {
                let lib_root_str = lib_root_str.clone();
                let uri = uri.clone();
                Box::pin(async move {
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
                    let media = media_items::ActiveModel {
                        media_type: Set("movie".to_string()),
                        title: Set("Matrix".to_string()),
                        sort_title: Set("matrix".to_string()),
                        year: Set(Some(1999)),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let target = version_targets::ActiveModel {
                        media_item_id: Set(media.id),
                        library_id: Set(lib.id),
                        root_folder_id: Set(rf.id),
                        label: Set("Default".to_string()),
                        folder_path: Set("Matrix (1999)".to_string()),
                        monitored: Set(true),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let client = download_clients::ActiveModel {
                        name: Set("qBit".to_string()),
                        client_type: Set("qbittorrent".to_string()),
                        protocol: Set("torrent".to_string()),
                        base_url: Set(uri),
                        priority: Set(1),
                        enabled: Set(true),
                        remove_completed: Set(true),
                        remove_failed: Set(true),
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
                        version_target_id: Set(Some(target.id)),
                        client_id: Set(Some(client.id)),
                        external_id: Set(Some(
                            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
                        )),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Matrix.1999.2160p.REMUX".to_string()),
                        state: Set(DownloadState::Downloading.as_str().to_string()),
                        files_checked: Set(true),
                        grabbed_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<_, crate::error::CoreError>((target.id, td.id))
                })
            })
            .await
            .unwrap();

        // First import v1 directly (so v2 via CDH will be an upgrade) and verify import_flow
        // does NOT enqueue any broken empty-infoHash cross-seed outbox row.
        rt.importer
            .import_file(crate::importer::ImportFileRequest {
                source_path: src_v1,
                version_target_id: VersionTargetId::new(target_id),
                episode_ids: Vec::new(),
                mode: crate::importer::ImportMode::Copy,
                replace_existing: true,
                tracked_download_id: None,
                source_title: Some("Matrix.1999.720p.WEB-DL".to_string()),
                protocol: Some(DownloadProtocol::Torrent),
                indexer_name: None,
                download_client_name: None,
            })
            .await
            .unwrap();

        let cs_after_v1 = outbox_events::Entity::find()
            .filter(outbox_events::Column::Topic.eq(OUTBOX_TOPIC_CROSS_SEED_WEBHOOK))
            .all(rt.db.read().conn())
            .await
            .unwrap();
        assert!(
            cs_after_v1.is_empty(),
            "import_flow must not enqueue per-file empty-infoHash cross-seed events"
        );

        let refresh_after_v1 = outbox_events::Entity::find()
            .filter(outbox_events::Column::Topic.eq(OUTBOX_TOPIC_MEDIA_SERVER_REFRESH))
            .all(rt.db.read().conn())
            .await
            .unwrap();
        assert_eq!(refresh_after_v1.len(), 1);
        let p_v1: serde_json::Value =
            serde_json::from_str(&refresh_after_v1[0].payload_json).unwrap();
        assert_eq!(p_v1["event"], "import");

        // Clear v1 outbox rows so we cleanly inspect v2 upgrade outbox rows.
        rt.db
            .write_tx(|tx| {
                Box::pin(async move {
                    outbox_events::Entity::delete_many().exec(tx).await?;
                    Ok::<_, crate::error::CoreError>(())
                })
            })
            .await
            .unwrap();

        // Now run CDH to import v2 as an upgrade!
        let summary = rt
            .acquisition
            .process_completed_downloads(CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(summary.imported, 1);

        let td_after = tracked_downloads::Entity::find_by_id(td_id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(td_after.state, DownloadState::Imported.as_str());

        let cs_events = outbox_events::Entity::find()
            .filter(outbox_events::Column::Topic.eq(OUTBOX_TOPIC_CROSS_SEED_WEBHOOK))
            .all(rt.db.read().conn())
            .await
            .unwrap();
        assert_eq!(cs_events.len(), 1);
        let cs_payload: serde_json::Value =
            serde_json::from_str(&cs_events[0].payload_json).unwrap();
        assert_eq!(
            cs_payload["info_hash"],
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        );

        let refresh_v2 = outbox_events::Entity::find()
            .filter(outbox_events::Column::Topic.eq(OUTBOX_TOPIC_MEDIA_SERVER_REFRESH))
            .all(rt.db.read().conn())
            .await
            .unwrap();
        assert_eq!(refresh_v2.len(), 1);
        let p_v2: serde_json::Value = serde_json::from_str(&refresh_v2[0].payload_json).unwrap();
        assert_eq!(p_v2["event"], "upgrade");
    }

    #[tokio::test]
    async fn try_trigger_fallback_search_scopes_season_pack_to_single_season_and_marks_delayed_fallback()
    {
        let (dir, rt) = setup_test_runtime("fallback_season_scope.db").await;
        let lib_root = dir.path().join("tv_lib");
        std::fs::create_dir_all(&lib_root).unwrap();

        // Mock Torznab indexer asserting that `season=2` is passed (NOT unscoped whole-series search).
        let idx_srv = MockServer::start().await;
        let rss_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>TestShow.S02.1080p.WEB-DL.DDP5.1.H264-ALT</title>
      <guid>guid-s02-alt</guid>
      <link>magnet:?xt=urn:btih:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb</link>
      <pubDate>Sun, 14 Dec 2026 00:00:00 +0000</pubDate>
      <size>4294967296</size>
      <torznab:attr name="seeders" value="25"/>
      <torznab:attr name="infohash" value="bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"/>
    </item>
  </channel>
</rss>"#;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("season", "2"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/xml")
                    .set_body_string(rss_xml),
            )
            .expect(1..)
            .mount(&idx_srv)
            .await;

        let qp = rt
            .quality
            .create_profile(crate::quality::SaveQualityProfileInput {
                name: "1080p Fallback".to_string(),
                media_type: marquee_domain::VirtualMediaType::Series,
                mode: marquee_domain::ProfileMode::Advanced,
                upgrade_allowed: true,
                cutoff_quality: "WEBDL-1080p".to_string(),
                min_format_score: 0,
                cutoff_format_score: 0,
                min_upgrade_increment: 1,
                qualities: vec![
                    marquee_domain::quality::QualityTierConfig {
                        name: "WEBDL-1080p".to_string(),
                        allowed: true,
                        min_mb_per_min: None,
                        max_mb_per_min: None,
                        group: None,
                    },
                    marquee_domain::quality::QualityTierConfig {
                        name: "Bluray-1080p".to_string(),
                        allowed: true,
                        min_mb_per_min: None,
                        max_mb_per_min: None,
                        group: None,
                    },
                ],
                format_scores: std::collections::BTreeMap::new(),
                simple_config: None,
            })
            .await
            .unwrap();

        let now = Utc::now().fixed_offset();
        let lib_root_str = lib_root.to_string_lossy().to_string();
        let idx_uri = idx_srv.uri();
        let qp_id = qp.id.as_i64();

        let (lib_id, rf_id, media_id, ep_ids) = rt
            .db
            .write_tx(|tx| {
                let lib_root_str = lib_root_str.clone();
                let idx_uri = idx_uri.clone();
                Box::pin(async move {
                    // Delay profile that holds torrent grabs for 60m so fallback creates a delayed grab!
                    delay_profiles::Entity::delete_many().exec(tx).await?;
                    delay_profiles::ActiveModel {
                        name: Set("Hold Torrents".to_string()),
                        priority: Set(1),
                        enabled: Set(true),
                        is_default: Set(true),
                        preferred_protocol: Set("usenet".to_string()),
                        usenet_delay_mins: Set(0),
                        torrent_delay_mins: Set(60),
                        fallback_protocol_delay_mins: Set(0),
                        min_usenet_age_mins: Set(0),
                        bypass_if_highest_quality: Set(false),
                        bypass_if_above_cf_score: Set(None),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    indexers::ActiveModel {
                        name: Set("MockTorznab".to_string()),
                        protocol: Set("torznab".to_string()),
                        base_url: Set(idx_uri),
                        categories_json: Set("[5000]".to_string()),
                        enabled: Set(true),
                        enable_rss: Set(true),
                        enable_interactive_search: Set(true),
                        enable_automatic_search: Set(true),
                        priority: Set(1),
                        rate_limit_per_min: Set(60),
                        minimum_seeders: Set(1),
                        use_proxy: Set(false),
                        api_path: Set("/api".to_string()),
                        allow_insecure_tls: Set(false),
                        freeleech_mode: Set("none".to_string()),
                        skip_stalled_strikes: Set(false),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    download_clients::ActiveModel {
                        name: Set("Dummy qBit".to_string()),
                        client_type: Set("qbittorrent".to_string()),
                        protocol: Set("torrent".to_string()),
                        base_url: Set("http://127.0.0.1:9".to_string()),
                        priority: Set(1),
                        enabled: Set(true),
                        remove_completed: Set(true),
                        remove_failed: Set(true),
                        add_paused: Set(false),
                        ignore_tls_errors: Set(false),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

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
                        title: Set("TestShow".to_string()),
                        sort_title: Set("testshow".to_string()),
                        year: Set(Some(2024)),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let s1 = seasons::ActiveModel {
                        media_item_id: Set(media.id),
                        season_number: Set(1),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let s2 = seasons::ActiveModel {
                        media_item_id: Set(media.id),
                        season_number: Set(2),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    episodes::ActiveModel {
                        media_item_id: Set(media.id),
                        season_id: Set(s1.id),
                        season_number: Set(1),
                        episode_number: Set(1),
                        title: Set(Some("S1E1".to_string())),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let s2e1 = episodes::ActiveModel {
                        media_item_id: Set(media.id),
                        season_id: Set(s2.id),
                        season_number: Set(2),
                        episode_number: Set(1),
                        title: Set(Some("S2E1".to_string())),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let s2e2 = episodes::ActiveModel {
                        media_item_id: Set(media.id),
                        season_id: Set(s2.id),
                        season_number: Set(2),
                        episode_number: Set(2),
                        title: Set(Some("S2E2".to_string())),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    Ok::<_, crate::error::CoreError>((
                        lib.id,
                        rf.id,
                        media.id,
                        vec![EpisodeId::new(s2e1.id), EpisodeId::new(s2e2.id)],
                    ))
                })
            })
            .await
            .unwrap();

        let target = rt
            .targets
            .create_target(crate::targets::CreateVersionTargetInput {
                media_item_id: marquee_domain::MediaItemId::new(media_id),
                library_id: marquee_domain::LibraryId::new(lib_id),
                root_folder_id: marquee_domain::RootFolderId::new(rf_id),
                label: "Default".to_string(),
                folder_path: "TestShow".to_string(),
                quality_profile_id: Some(marquee_domain::QualityProfileId::new(qp_id)),
                monitored: true,
                monitor_preset: marquee_domain::MonitorPreset::All,
                edition: None,
                preferred_language: None,
                minimum_availability: marquee_domain::MinimumAvailability::Released,
                use_season_folders: true,
                source_kind: marquee_domain::SourceKind::Manual,
                tag_ids: vec![],
                inherit_library_defaults: false,
            })
            .await
            .unwrap();
        let target_id = target.summary.id.as_i64();

        let td_row = rt
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let td = tracked_downloads::ActiveModel {
                        media_item_id: Set(Some(media_id)),
                        version_target_id: Set(Some(target_id)),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("TestShow.S02.1080p.WEB-DL-BAD".to_string()),
                        state: Set(DownloadState::Failed.as_str().to_string()),
                        fallback_triggered: Set(false),
                        grabbed_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<_, crate::error::CoreError>(td)
                })
            })
            .await
            .unwrap();

        rt.acquisition
            .try_trigger_fallback_search(&td_row, &ep_ids)
            .await;

        let delayed_rows = pending_delayed_grabs::Entity::find()
            .filter(pending_delayed_grabs::Column::VersionTargetId.eq(target_id))
            .all(rt.db.read().conn())
            .await
            .unwrap();
        assert_eq!(delayed_rows.len(), 1);
        assert!(
            delayed_rows[0].fallback_triggered,
            "newly created delayed fallback grab must be marked fallback_triggered=true"
        );
    }

    #[test]
    fn find_live_item_matches_v2_64char_and_40char_truncated_hashes() {
        let v2_full = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let v2_prefix40 = &v2_full[..40];

        let mut map40 = HashMap::new();
        let item = make_queue_item(
            "1",
            DownloadClientType::Qbittorrent,
            v2_prefix40,
            "V2.Movie.2025",
            "downloading",
        );
        map40.insert((1, v2_prefix40.to_string()), item);
        assert!(find_live_item(&map40, 1, v2_full, false).is_some());

        let mut map64 = HashMap::new();
        let item64 = make_queue_item(
            "1",
            DownloadClientType::Qbittorrent,
            v2_full,
            "V2.Movie.2025",
            "downloading",
        );
        map64.insert((1, v2_full.to_string()), item64);
        assert!(find_live_item(&map64, 1, v2_prefix40, false).is_some());
    }

    #[tokio::test]
    async fn unpack_wait_window_preserves_retry_count_and_escalates_after_45_minutes() {
        use super::{CdhCycleSummary, UNPACK_WAIT_STATUS_PREFIX};
        use crate::error::CoreError;

        let dir = tempfile::TempDir::new().unwrap();
        let db_url = format!(
            "sqlite://{}?mode=rwc",
            dir.path().join("unpack_wait.db").display()
        );
        let db = DbPools::connect_and_migrate(&db_url).await.unwrap();
        let rt = AppRuntime::new(db.clone(), Arc::new(SecretKey::ephemeral_for_tests()));
        let now = Utc::now().fixed_offset();

        let td = db
            .write_tx(|tx| {
                Box::pin(async move {
                    let row = tracked_downloads::ActiveModel {
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Big.4K.Remux.2025".to_string()),
                        state: Set(DownloadState::Downloading.as_str().to_string()),
                        retry_count: Set(0),
                        grabbed_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<_, CoreError>(row)
                })
            })
            .await
            .unwrap();

        let mut summary = CdhCycleSummary::default();
        // Cycle 1: first-seen unpack marker sets status_message without incrementing retry_count.
        assert!(
            rt.acquisition
                .record_unpack_wait(&td, DownloadState::Downloading, &mut summary)
                .await
                .unwrap()
        );
        let after1 = tracked_downloads::Entity::find_by_id(td.id)
            .one(db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after1.state, DownloadState::Downloading.as_str());
        assert_eq!(after1.retry_count, 0);
        assert!(
            after1
                .status_message
                .as_deref()
                .is_some_and(|m| m.starts_with(UNPACK_WAIT_STATUS_PREFIX))
        );
        assert_eq!(summary.needs_manual, 0);

        // Cycle 2..5 (within 45m): still waiting, retry_count stays 0, updated_at preserved.
        for _ in 0..4 {
            assert!(
                !rt.acquisition
                    .record_unpack_wait(&after1, DownloadState::Downloading, &mut summary)
                    .await
                    .unwrap()
            );
        }
        let after_wait = tracked_downloads::Entity::find_by_id(td.id)
            .one(db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after_wait.state, DownloadState::Downloading.as_str());
        assert_eq!(after_wait.retry_count, 0);
        assert_eq!(after_wait.updated_at, after1.updated_at);

        // Simulate 46 minutes elapsed since first unpack detection -> escalates to NeedsManualImport.
        let mut expired = after_wait;
        expired.updated_at = (Utc::now() - Duration::minutes(46)).fixed_offset();
        assert!(
            rt.acquisition
                .record_unpack_wait(&expired, DownloadState::Downloading, &mut summary)
                .await
                .unwrap()
        );
        let final_row = tracked_downloads::Entity::find_by_id(td.id)
            .one(db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(final_row.state, DownloadState::NeedsManualImport.as_str());
        assert_eq!(final_row.retry_count, 0);
        assert_eq!(summary.needs_manual, 1);
    }

    #[tokio::test]
    async fn client_moving_does_not_enter_relocating_and_auto_blocklist_setting_is_honored() {
        use marquee_db::entities::download_blocklist;
        use crate::error::CoreError;
        use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let dir = tempfile::TempDir::new().unwrap();
        let db_url = format!(
            "sqlite://{}?mode=rwc",
            dir.path().join("moving_blocklist.db").display()
        );
        let db = DbPools::connect_and_migrate(&db_url).await.unwrap();
        let rt = AppRuntime::new(db.clone(), Arc::new(SecretKey::ephemeral_for_tests()));

        // Disable auto_blocklist_on_failure in AutomationSettings
        let auto = AutomationSettings {
            auto_blocklist_on_failure: false,
            ..AutomationSettings::default()
        };
        rt.config_store
            .set_json(CONFIG_KEY_AUTOMATION, &auto, 1)
            .await
            .unwrap();

        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {
                    "hash": "1111111111111111111111111111111111111111",
                    "name": "Moving.Release.2025",
                    "state": "moving",
                    "size": 1000,
                    "amount_left": 0,
                    "progress": 1.0,
                    "content_path": "/downloads/Moving.Release.2025"
                },
                {
                    "hash": "2222222222222222222222222222222222222222",
                    "name": "Failed.Release.2025",
                    "state": "error",
                    "size": 1000,
                    "amount_left": 500,
                    "progress": 0.5,
                    "content_path": "/downloads/Failed.Release.2025"
                }
            ])))
            .mount(&srv)
            .await;

        let now = Utc::now().fixed_offset();
        let base_url = srv.uri();
        let (td_moving_id, td_failed_id) = db
            .write_tx(|tx| {
                let base_url = base_url.clone();
                Box::pin(async move {
                    let client = download_clients::ActiveModel {
                        name: Set("qBit".to_string()),
                        client_type: Set("qbittorrent".to_string()),
                        protocol: Set("torrent".to_string()),
                        base_url: Set(base_url),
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
                    let td_moving = tracked_downloads::ActiveModel {
                        client_id: Set(Some(client.id)),
                        external_id: Set(Some("1111111111111111111111111111111111111111".into())),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Moving.Release.2025".to_string()),
                        state: Set(DownloadState::Queued.as_str().to_string()),
                        grabbed_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let td_failed = tracked_downloads::ActiveModel {
                        client_id: Set(Some(client.id)),
                        external_id: Set(Some("2222222222222222222222222222222222222222".into())),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Failed.Release.2025".to_string()),
                        state: Set(DownloadState::Downloading.as_str().to_string()),
                        grabbed_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<_, CoreError>((td_moving.id, td_failed.id))
                })
            })
            .await
            .unwrap();

        let summary = rt
            .acquisition
            .process_completed_downloads(CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(summary.failed, 1);

        let moving_after = tracked_downloads::Entity::find_by_id(td_moving_id)
            .one(db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            moving_after.state,
            DownloadState::Downloading.as_str(),
            "client-initiated moving must stay in Downloading and never enter Relocating"
        );

        let failed_after = tracked_downloads::Entity::find_by_id(td_failed_id)
            .one(db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(failed_after.state, DownloadState::Failed.as_str());

        let blocklist_rows = download_blocklist::Entity::find()
            .all(db.read().conn())
            .await
            .unwrap();
        assert!(
            blocklist_rows.is_empty(),
            "auto_blocklist_on_failure=false must prevent auto-blocklisting failed downloads"
        );
    }
}
