//! Active download hygiene, stall/slow classification, and packed-archive screening for CDH.
//!
//! Owns `classify_slow_or_stalled_with_client_state`, `has_recovered_from_stall_with_client_state`,
//! active torrent file-list hygiene screening (`screen_active_torrent_hygiene`), and packed-archive
//! wait/timeout handling. Does *not* own the main poll cycle (`cycle`) or CAS persistence (`transitions`).
//! Invariant: honors `stalled_max_progress_pct` (H&R protection), skips 0 B/s secondary Usenet slots
//! when another slot is active, and never holds DB write transactions across client HTTP calls.

use chrono::{Duration, Utc};
use marquee_db::entities::{download_clients, tracked_downloads};
use marquee_domain::hygiene::{CompiledHygienePolicy, HygieneVerdict};
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::{
    ActivityEventType, DownloadClientType, DownloadEvent, DownloadState, EpisodeId,
};
use marquee_integrations::downloads::{DownloadClient, QueueItem, RemotePathMappingRule};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

use crate::acquisition::AcquisitionService;
use crate::error::CoreError;
use crate::settings::AutomationSettings;

use super::CdhCycleSummary;

const PACKED_ARCHIVE_WAIT_STATUS_PREFIX: &str =
    "Download contains packed archives awaiting extraction";

/// Minimum sustained speed (16 KiB/s) required to clear an already-active `stalled_since`
/// timer when `min_download_speed_kbps == 0`, preventing a dead torrent oscillating
/// `0 B/s <-> 2 KB/s` from resetting the stalled timer indefinitely.
const STALLED_RECOVERY_MIN_BPS: u64 = 16 * 1024;

pub(super) enum EarlyHygieneResult {
    Continue,
    BlockedAndRemoved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SlowOrStalledReason {
    MetadataStuck,
    StalledZeroSpeed,
    SlowSpeed,
    ExcessiveEta,
}

pub(super) fn is_download_stalled(status: &str, live: &QueueItem) -> bool {
    // NEVER treat queued/waiting/allocating/checking/paused downloads as stalled.
    !live.is_metadata_stalled
        && matches!(status, "downloading" | "stalled")
        && live.progress_pct < 100.0
        && live.download_speed_bps == 0
        && (live.is_stalled || live.seeder_count == Some(0))
}

#[cfg(test)]
pub(super) fn classify_slow_or_stalled(
    status: &str,
    live: &QueueItem,
    cfg: &AutomationSettings,
) -> Option<SlowOrStalledReason> {
    classify_slow_or_stalled_with_client_state(status, live, cfg, false)
}

pub(super) fn classify_slow_or_stalled_with_client_state(
    status: &str,
    live: &QueueItem,
    cfg: &AutomationSettings,
    client_has_active_usenet_speed: bool,
) -> Option<SlowOrStalledReason> {
    if live.is_metadata_stalled {
        return Some(SlowOrStalledReason::MetadataStuck);
    }
    if !matches!(status, "downloading" | "stalled") || live.progress_pct >= 100.0 {
        return None;
    }
    // SABnzbd/NZBGet only report aggregate download speed on the first downloading slot; never
    // evict secondary 0 B/s Usenet slots while the client is actively downloading.
    if client_has_active_usenet_speed
        && live.protocol == marquee_domain::DownloadProtocol::Usenet
        && live.download_speed_bps == 0
    {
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
#[cfg(test)]
pub(super) fn has_recovered_from_stall(
    status: &str,
    live: &QueueItem,
    cfg: &AutomationSettings,
) -> bool {
    has_recovered_from_stall_with_client_state(status, live, cfg, false)
}

pub(super) fn has_recovered_from_stall_with_client_state(
    status: &str,
    live: &QueueItem,
    cfg: &AutomationSettings,
    client_has_active_usenet_speed: bool,
) -> bool {
    if !matches!(status, "downloading" | "stalled") {
        return true;
    }
    if client_has_active_usenet_speed
        && live.protocol == marquee_domain::DownloadProtocol::Usenet
        && live.download_speed_bps == 0
    {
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

impl AcquisitionService {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn screen_active_torrent_hygiene(
        &self,
        td: &tracked_downloads::Model,
        cur_state: DownloadState,
        client_row: &download_clients::Model,
        existing_adapter: Option<&dyn DownloadClient>,
        ext_id: &str,
        live_ext_id: &str,
        target_path: Option<&std::path::Path>,
        target_is_shared_root: bool,
        client_live_items: &[QueueItem],
        mappings: &[RemotePathMappingRule],
        read_only_mode: bool,
        auto_blocklist_on_failure: bool,
        compiled_hygiene: &CompiledHygienePolicy,
        summary: &mut CdhCycleSummary,
        any_changed: &mut bool,
    ) -> Result<EarlyHygieneResult, CoreError> {
        let owned_adapter;
        let adapter: &dyn DownloadClient = match existing_adapter {
            Some(a) => a,
            None => match self.build_client_adapter(client_row) {
                Ok(a) => {
                    owned_adapter = a;
                    owned_adapter.as_ref()
                }
                Err(_) => return Ok(EarlyHygieneResult::Continue),
            },
        };
        let Ok(entries) = adapter.list_files(live_ext_id).await else {
            return Ok(EarlyHygieneResult::Continue);
        };
        if entries.is_empty() {
            return Ok(EarlyHygieneResult::Continue);
        }

        let paths: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
        let blocked_msg = match compiled_hygiene.inspect(&paths) {
            HygieneVerdict::PackedArchiveOnly
                if compiled_hygiene.block_packed_archives()
                    && compiled_hygiene.packed_archive_wait_mins() == 0 =>
            {
                let offending = paths.first().copied().unwrap_or("archive");
                Some(format!(
                    "Blocked by download hygiene policy: packed_archive_only ({offending})"
                ))
            }
            HygieneVerdict::Clean | HygieneVerdict::PackedArchiveOnly => None,
            HygieneVerdict::Blocked {
                reason,
                offending_file,
            } => Some(format!(
                "Blocked by download hygiene policy: {reason} ({offending_file})"
            )),
        };

        if let Some(msg) = blocked_msg {
            if let Ok(next_state) = cur_state.transition(DownloadEvent::DownloadFailed)
                && self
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
                let client_type = client_row.client_type.parse::<DownloadClientType>().ok();
                let delete_files = !self
                    .client_queue_shares_payload_path(
                        client_row,
                        client_type,
                        live_ext_id,
                        target_path,
                        target_is_shared_root,
                        client_live_items,
                        Some(adapter),
                        mappings,
                    )
                    .await;
                self.try_remove_failed_from_client(
                    td.id,
                    client_row,
                    ext_id,
                    live_ext_id,
                    delete_files,
                    read_only_mode,
                    Some(adapter),
                )
                .await;
                return Ok(EarlyHygieneResult::BlockedAndRemoved);
            }
            return Ok(EarlyHygieneResult::Continue);
        }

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

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn handle_packed_archive_only(
        &self,
        td: &tracked_downloads::Model,
        cur_state: DownloadState,
        client_row: &download_clients::Model,
        existing_adapter: Option<&dyn DownloadClient>,
        ext_id: &str,
        live: &QueueItem,
        client_live_items: &[QueueItem],
        mappings: &[RemotePathMappingRule],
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
                let client_type = client_row.client_type.parse::<DownloadClientType>().ok();
                let protocol = td
                    .protocol
                    .parse::<marquee_domain::DownloadProtocol>()
                    .unwrap_or(marquee_domain::DownloadProtocol::Torrent);
                let delete_files = if protocol == marquee_domain::DownloadProtocol::Torrent {
                    let out_path = live
                        .mapped_output_path
                        .as_deref()
                        .or(live.remote_output_path.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(std::path::Path::new);
                    !self
                        .client_queue_shares_payload_path(
                            client_row,
                            client_type,
                            &live.external_id,
                            out_path,
                            live.output_path_is_shared_root,
                            client_live_items,
                            existing_adapter,
                            mappings,
                        )
                        .await
                } else {
                    true
                };
                self.try_remove_failed_from_client(
                    td.id,
                    client_row,
                    ext_id,
                    &live.external_id,
                    delete_files,
                    media_cfg.read_only_mode,
                    existing_adapter,
                )
                .await;
                self.queue_fallback_search_if_eligible(td, td_eps, summary)
                    .await;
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
}
