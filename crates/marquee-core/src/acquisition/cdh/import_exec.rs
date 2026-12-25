//! Completed download import execution, unpack-wait handling, and post-import cleanup.
//!
//! Owns `import_completed_tracked_download`: resolving video files inside completed download paths,
//! verifying unpack/hygiene readiness, invoking `ImportService::import_file`, and handling seeding
//! retention or client removal. Does *not* own manual-import path validation (`manual_import`).
//! Invariant: file probing/copying runs outside DB write transactions; per-episode claims are
//! heartbeated so long multi-file imports are never reaped as stuck.

use std::path::PathBuf;

use chrono::Utc;
use marquee_db::entities::{download_clients, indexers, tracked_downloads};
use marquee_domain::hygiene::{CompiledHygienePolicy, HygieneVerdict};
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::{
    ActivityEventType, DownloadClientType, DownloadEvent, DownloadProtocol, DownloadState,
    EpisodeId, TrackedDownloadId, VersionTargetId,
};
use marquee_integrations::downloads::{QueueItem, supports_relocate};
use marquee_integrations::http::redact_urls_in_text;

use crate::acquisition::AcquisitionService;
use crate::error::CoreError;
use crate::importer::{ImportFileRequest, ImportMode};
use crate::media_fs::TransferOutcome;
use crate::settings::AutomationSettings;

use super::discovery::{discover_output_files, validate_output_path_safety};
use super::{
    CdhCycleSummary, has_active_unpack_markers, is_seeding_finished, path_is_within,
    resolve_relocate_target,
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

        let reloc_path = resolve_relocate_target(raw_reloc_path, live.category.as_deref());
        let already_relocated = live
            .remote_output_path
            .as_deref()
            .is_some_and(|r| path_is_within(r, &reloc_path));
        if already_relocated {
            return Ok(false);
        }

        match self.build_client_adapter(client_row) {
            Ok(adapter) => match adapter.relocate(&live.external_id, &reloc_path).await {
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
            },
            Err(err) => {
                tracing::warn!(
                    tracked_download_id = td.id,
                    error = %redact_urls_in_text(&err.to_string()),
                    "CDH failed to build client adapter for relocation"
                );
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

        if self
            .maybe_relocate_before_import(
                td,
                cur_state,
                client_row,
                client_type,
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
                self.try_remove_failed_from_client(
                    td.id,
                    client_row,
                    ext_id,
                    &live.external_id,
                    media_cfg.read_only_mode,
                    None,
                )
                .await;
                self.try_trigger_fallback_search(td, td_eps).await;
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
                    self.try_remove_failed_from_client(
                        td.id,
                        client_row,
                        ext_id,
                        &live.external_id,
                        media_cfg.read_only_mode,
                        None,
                    )
                    .await;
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

        let cross_seed_event = super::build_cross_seed_outbox_event(
            td.id,
            protocol,
            Some(ext_id),
            &output_path,
            auto_cfg,
        );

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
            let has_sibling = if !any_already_in_place {
                self.has_non_terminal_sibling_for_external_id(td.id, client_row.id, ext_id)
                    .await?
            } else {
                false
            };
            if !should_remove_now
                && !any_already_in_place
                && client_type.is_some_and(|ct| {
                    marquee_integrations::downloads::client_capabilities(ct)
                        .supports_post_import_category
                })
            {
                let mut opts: marquee_domain::DownloadClientOptions =
                    serde_json::from_str(&client_row.options_json).unwrap_or_default();
                opts.normalize();
                if let Some(ref post_cat) = opts.post_import_category {
                    if has_sibling {
                        tracing::info!(
                            tracked_download_id = td.id,
                            client_id = client_row.id,
                            client_name = %client_row.name,
                            external_id = %ext_id,
                            category = %post_cat,
                            "CDH skipping post-import category change because another non-terminal tracked download shares the same external_id"
                        );
                    } else if let Ok(adapter) = self.build_client_adapter(client_row)
                        && let Err(err) = adapter.set_category(&live.external_id, post_cat).await
                    {
                        tracing::warn!(
                            tracked_download_id = td.id,
                            client_name = %client_row.name,
                            category = %post_cat,
                            error = %redact_urls_in_text(&err.to_string()),
                            "CDH failed to update post-import download category"
                        );
                    }
                }
            }
            if should_remove_now && !any_already_in_place {
                if has_sibling {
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
}
