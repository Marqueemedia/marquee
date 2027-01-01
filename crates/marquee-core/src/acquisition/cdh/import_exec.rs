//! Completed download import execution and unpack-wait handling.
//!
//! Owns `import_completed_tracked_download`: resolving video files inside completed download paths,
//! verifying unpack/hygiene readiness, invoking `ImportService::import_file`, and delegating
//! post-import finalization, seeding retention, and client cleanup to `cdh::finalize`.
//! Does *not* own manual-import path validation (`manual_import`).
//! Invariant: file probing/copying runs outside DB write transactions; per-episode claims are
//! heartbeated so long multi-file imports are never reaped as stuck.

use std::path::PathBuf;

use marquee_db::entities::{download_clients, indexers, tracked_downloads};
use marquee_domain::hygiene::{CompiledHygienePolicy, HygieneVerdict};
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::{
    ActivityEventType, DownloadClientType, DownloadEvent, DownloadProtocol, DownloadState,
    EpisodeId, TrackedDownloadId, VersionTargetId,
};
use marquee_integrations::downloads::{
    DownloadClient, QueueItem, RemotePathMappingRule, supports_relocate,
};
use marquee_integrations::http::redact_urls_in_text;

use crate::acquisition::AcquisitionService;
use crate::error::CoreError;
use crate::importer::{ImportFileRequest, ImportMode};
use crate::media_fs::TransferOutcome;
use crate::settings::AutomationSettings;

use super::discovery::{ImportPlanOutcome, discover_output_files, validate_output_path_safety};
use super::finalize::FinalizeImportedRequest;
use super::{
    CdhCycleSummary, has_active_unpack_markers, path_is_within,
    resolve_relocate_target_for_tracked,
};

pub(super) fn is_corrupt_media_import_error(err: &CoreError) -> bool {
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

impl AcquisitionService {
    /// Initiates opt-in pre-import torrent relocation when configured on a relocation-capable
    /// client and the torrent has not yet been moved to the target directory.
    /// Returns `Ok(true)` if relocation was triggered (or failed and recorded a retry) so the
    /// caller should defer import to a subsequent cycle.
    #[allow(clippy::too_many_arguments)]
    async fn maybe_relocate_before_import(
        &self,
        td: &tracked_downloads::Model,
        cur_state: DownloadState,
        client_row: &download_clients::Model,
        client_type: Option<DownloadClientType>,
        existing_adapter: Option<&dyn DownloadClient>,
        live: &QueueItem,
        protocol: DownloadProtocol,
        summary: &mut CdhCycleSummary,
        any_changed: &mut bool,
    ) -> Result<bool, CoreError> {
        if cur_state == DownloadState::Relocating
            || protocol != DownloadProtocol::Torrent
            || !client_type.is_some_and(supports_relocate)
        {
            return Ok(false);
        }
        let Some(raw_reloc_path) = client_row
            .seed_relocate_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(false);
        };

        let reloc_path = resolve_relocate_target_for_tracked(
            raw_reloc_path,
            td.category.as_deref(),
            live.category.as_deref(),
            &live.labels,
        );
        if reloc_path.is_empty() {
            tracing::warn!(
                tracked_download_id = td.id,
                client_name = %client_row.name,
                template = %raw_reloc_path,
                "CDH skipping relocation because resolved destination path is empty"
            );
            return Ok(false);
        }
        let already_relocated = live
            .remote_output_path
            .as_deref()
            .is_some_and(|r| path_is_within(r, &reloc_path));
        if already_relocated {
            return Ok(false);
        }

        let owned_adapter;
        let adapter: &dyn DownloadClient = match existing_adapter {
            Some(a) => a,
            None => match self.build_client_adapter(client_row) {
                Ok(a) => {
                    owned_adapter = a;
                    owned_adapter.as_ref()
                }
                Err(err) => {
                    tracing::warn!(
                        tracked_download_id = td.id,
                        error = %redact_urls_in_text(&err.to_string()),
                        "CDH failed to build client adapter for relocation"
                    );
                    return Ok(true);
                }
            },
        };
        match adapter.relocate(&live.external_id, &reloc_path).await {
            Ok(()) => {
                if let Ok(next_state) = cur_state.transition(DownloadEvent::RelocationStarted)
                    && self
                        .transition_simple(
                            td.id,
                            cur_state,
                            next_state,
                            Some(&format!("Relocating torrent to '{reloc_path}' before import")),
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
        }
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn import_completed_tracked_download(
        &self,
        td: &tracked_downloads::Model,
        cur_state: DownloadState,
        client_row: &download_clients::Model,
        client_type: Option<DownloadClientType>,
        existing_adapter: Option<&dyn DownloadClient>,
        client_live_items: &[QueueItem],
        mappings: &[RemotePathMappingRule],
        ext_id: &str,
        live: &QueueItem,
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

        if self
            .maybe_relocate_before_import(
                td,
                cur_state,
                client_row,
                client_type,
                existing_adapter,
                live,
                protocol,
                summary,
                any_changed,
            )
            .await?
        {
            return Ok(());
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
        .map_err(|e| {
            CoreError::Internal(anyhow::anyhow!("Output path safety check panicked: {e}"))
        })?;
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
                    existing_adapter,
                    ext_id,
                    live,
                    client_live_items,
                    mappings,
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

        let preplanned = if !disc.video_files.is_empty()
            && !matches!(disk_verdict, HygieneVerdict::Blocked { .. })
        {
            let outcome = self.plan_import_files(td, &disc, td_eps).await;
            if matches!(outcome, ImportPlanOutcome::AwaitingArchiveExtraction) {
                let wait_mins = i64::from(compiled_hygiene.packed_archive_wait_mins());
                if self
                    .handle_packed_archive_only(
                        td,
                        cur_state,
                        client_row,
                        existing_adapter,
                        ext_id,
                        live,
                        client_live_items,
                        mappings,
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
            Some(outcome)
        } else {
            None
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

        if let HygieneVerdict::Blocked {
            reason,
            offending_file,
        } = disk_verdict
        {
            let failed = importing_state
                .transition(DownloadEvent::DownloadFailed)
                .unwrap_or(DownloadState::Failed);
            let msg = format!("Blocked by download hygiene policy: {reason} ({offending_file})");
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
                let delete_files = if protocol == DownloadProtocol::Torrent {
                    !self
                        .client_queue_shares_payload_path(
                            client_row,
                            client_type,
                            &live.external_id,
                            Some(&output_path),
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
                self.queue_fallback_search_if_eligible(td, td_eps, summary).await;
            }
            return Ok(());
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

        let import_plan = match preplanned.unwrap_or(ImportPlanOutcome::NeedsManual(
            "No video files found in completed download".to_string(),
        )) {
            ImportPlanOutcome::Ready(p) => p,
            ImportPlanOutcome::AwaitingArchiveExtraction => {
                self.mark_needs_manual(
                    td.id,
                    importing_state,
                    "Season pack contains unextracted archive files (.rar/.zip/.7z); waiting for extraction or manual import",
                    summary,
                )
                .await?;
                return Ok(());
            }
            ImportPlanOutcome::NeedsManual(reason) => {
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

        let is_multi_file = import_plan.len() > 1;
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
                    source_title: if is_multi_file {
                        None
                    } else {
                        Some(td.release_title.clone())
                    },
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
                    let claim_keys: Vec<String> = file_eps
                        .iter()
                        .map(|eid| format!("target:{}:ep:{}", target_id.as_i64(), eid.as_i64()))
                        .collect();
                    self.heartbeat_and_release_claims(td.id, importing_state, claim_keys)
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
                    self.heartbeat_and_release_claims(td.id, importing_state, Vec::new())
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
                    let delete_files = if protocol == DownloadProtocol::Torrent {
                        !self
                            .client_queue_shares_payload_path(
                                client_row,
                                client_type,
                                &live.external_id,
                                Some(&output_path),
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
                    self.queue_fallback_search_if_eligible(td, td_eps, summary).await;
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

        if self
            .finalize_imported_tracked_download(FinalizeImportedRequest {
                td,
                importing_state,
                client_row: Some(client_row),
                live_item: Some(live),
                existing_adapter,
                client_live_items: Some(client_live_items),
                mappings,
                seeding_eps: td_eps,
                indexer_opt,
                output_path: &output_path,
                allow_local_cleanup: true,
                any_already_in_place,
                read_only_mode: media_cfg.read_only_mode,
                auto_cfg,
                status_prefix: "Imported",
            })
            .await?
        {
            summary.imported += 1;
            if let Some(ref mp) = self.mobile_push {
                let _ = mp
                    .enqueue_progress_updates(
                        target_id,
                        (td_eps.len() == 1).then(|| td_eps[0]),
                        marquee_integrations::mobile_push::LiveActivityStage::Available,
                        100,
                        None,
                    )
                    .await;
            }
        }
        Ok(())
    }
}
