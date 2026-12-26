//! End-to-end single-file import orchestration (`ImportService::import_file`).
//!
//! Owns hygiene validation, optional `ffprobe` inspection, naming/relocation coordination,
//! atomic `media_files` + `activity_history` + outbox commits, and post-commit hook/event dispatch.
//! Does *not* own blocking disk transfers (`importer::transfer`) or relocation rules (`importer::relocation`).
//! Invariants: honors Read-Only Safe Mode, acquires per-target lock, and runs ffprobe/disk I/O outside write TXs.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use marquee_db::entities::{
    activity_history, episodes, media_file_episodes, media_files, version_targets,
};
use marquee_db::rollups::recompute_target_rollups;
use marquee_domain::hygiene::{CompiledHygienePolicy, HygieneVerdict};
use marquee_domain::quality::{CompiledRuleset, QualityProfile};
use marquee_domain::{
    ActivityEventType, ActivityHistoryId, EpisodeId, LibraryId, MediaItemId, QualityProfileId,
    TrackedDownloadId, VersionTargetId,
};
use marquee_integrations::mediainfo::{ProbeError, ProbedMediaInfo};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use serde_json::json;

use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::media_fs::{
    ExtractedFileMetadata, OUTBOX_TOPIC_MEDIA_SERVER_REFRESH, OUTBOX_TOPIC_NOTIFICATION_DISPATCH,
    TransferMode, TransferOutcome, extract_file_metadata_with_context, hash_dedup_key,
    is_forbidden_system_path, is_within_data_dir, load_hygiene_policy,
    load_media_management_config, reject_ancestor_symlinks_for_field, resolve_target_base_dir,
};
use crate::outbox::{OutboxDispatcher, OutboxEventInput};
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

use super::naming::{
    build_naming_context, clean_opt_len, model_to_media_file_view, render_relative_path,
};
use super::relocation::ImportRelocationPlan;
use super::transfer::{
    PrepareTransferInput, RetireFilesInput, append_rollback_warning, prepare_and_transfer_import,
    retire_import_files, rollback_disk_transfer,
};
use super::{
    ImportFileRequest, ImportFileResult, ImportMode, ImportService, TargetImportContext,
};

struct ImportCommitInput {
    target_id: i64,
    media_item_id: i64,
    old_library_id: i64,
    library_id: i64,
    item_title: String,
    final_rel_path: String,
    size_bytes: i64,
    ep_ids_raw: Vec<i64>,
    primary_episode_id: Option<i64>,
    superseded_ids: Vec<i64>,
    replaced_rel_paths: Vec<String>,
    extra_rel_paths: Vec<String>,
    meta: ExtractedFileMetadata,
    edition_clean: Option<String>,
    orig_name_clean: Option<String>,
    req_source_title: String,
    protocol_str: Option<String>,
    indexer_name: Option<String>,
    client_name: Option<String>,
    tracked_download_id: Option<i64>,
    updated_standalone_folder_path: Option<String>,
    reloc_tx_info: Option<(i64, i64, String, String, i64, Option<i64>)>,
    old_refresh_path_str: Option<String>,
    dest_parent_str: String,
    refresh_dedup_key: String,
    is_upgrade: bool,
    outcome: TransferOutcome,
    copy_fallback_warning: bool,
    profile: Option<QualityProfile>,
    ruleset: Arc<CompiledRuleset>,
}

impl ImportService {
    pub async fn import_file(
        &self,
        req: ImportFileRequest,
    ) -> Result<ImportFileResult, CoreError> {
        let cfg = load_media_management_config(&self.config_store).await?;
        if cfg.read_only_mode {
            return Err(CoreError::Forbidden(
                "Read-Only Safe Mode is enabled; filesystem imports are blocked".to_string(),
            ));
        }
        let hygiene = load_hygiene_policy(&self.config_store).await?;

        let mut target_guard = Some(self.target_locks.lock_target(req.version_target_id).await);
        let mut _multi_target_guard = None;

        let mut size_bytes = validate_source_file(&req.source_path, self.data_dir.as_deref()).await?;
        let mut ctx = self.load_target_context(req.version_target_id).await?;
        let compiled_hygiene = CompiledHygienePolicy::compile(&hygiene);
        let src_file_name = self
            .enforce_hygiene(&ctx, &req, &compiled_hygiene)
            .await?;

        let (mut ep_ids_raw, mut matched_episodes) = resolve_matched_episodes(&ctx, &req.episode_ids)?;

        let mut profile = match ctx.target.quality_profile_id {
            Some(pid) => Some(
                self.quality
                    .get_domain_profile(QualityProfileId::new(pid))
                    .await?,
            ),
            None => None,
        };
        let ruleset = self.quality.compiled_ruleset().await?;

        let probed = if cfg.use_ffprobe {
            let raw_probe = self.prober.probe_file_detailed(&req.source_path).await;
            match evaluate_ffprobe_verdict(raw_probe) {
                Ok(info) => info,
                Err(ProbeVerdictError::Corrupt(msg)) => {
                    let src_str = req.source_path.to_string_lossy().to_string();
                    self.record_import_failed(
                        &ctx,
                        &req,
                        req.source_title.as_deref().unwrap_or(&src_file_name),
                        "corrupt_or_unplayable_media",
                        &src_str,
                    )
                    .await;
                    return Err(CoreError::validation(
                        format!("Source file '{}': {msg}", req.source_path.display()),
                        Some("source_path"),
                    ));
                }
                Err(ProbeVerdictError::Transient(msg)) => {
                    return Err(CoreError::Internal(anyhow::anyhow!(
                        "Temporary ffprobe error for '{}': {msg}",
                        req.source_path.display()
                    )));
                }
            }
        } else {
            None
        };

        let orig_name = req
            .source_title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&src_file_name);
        let mut meta = extract_file_metadata_with_context(
            &src_file_name,
            Some(orig_name),
            size_bytes,
            ctx.media_item.runtime_mins,
            ctx.media_item.original_language.as_deref(),
            &[],
            ctx.media_item.year,
            probed.as_ref(),
            profile.as_ref(),
            Some(ruleset.as_ref()),
        );

        let mut old_root_path = PathBuf::from(&ctx.root_folder.path);
        let mut old_folder_path = ctx.target.folder_path.clone();

        let mut relocation: Option<ImportRelocationPlan> = self
            .plan_import_relocation(&ctx, &meta, &old_root_path, &old_folder_path)
            .await?;

        // When import relocation selects ReplaceExisting on a sibling target, acquire BOTH
        // target locks in ascending ID order and reload state before transferring/deleting.
        if let Some(sib_id) = relocation.as_ref().and_then(|r| r.replace_sibling_id) {
            drop(target_guard.take());
            _multi_target_guard = Some(
                self.target_locks
                    .lock_targets([req.version_target_id, VersionTargetId::new(sib_id)])
                    .await,
            );
            size_bytes = validate_source_file(&req.source_path, self.data_dir.as_deref()).await?;
            ctx = self.load_target_context(req.version_target_id).await?;
            let (re_ep_ids, re_matched) = resolve_matched_episodes(&ctx, &req.episode_ids)?;
            ep_ids_raw = re_ep_ids;
            matched_episodes = re_matched;
            profile = match ctx.target.quality_profile_id {
                Some(pid) => Some(
                    self.quality
                        .get_domain_profile(QualityProfileId::new(pid))
                        .await?,
                ),
                None => None,
            };
            meta = extract_file_metadata_with_context(
                &src_file_name,
                Some(orig_name),
                size_bytes,
                ctx.media_item.runtime_mins,
                ctx.media_item.original_language.as_deref(),
                &[],
                ctx.media_item.year,
                probed.as_ref(),
                profile.as_ref(),
                Some(ruleset.as_ref()),
            );
            old_root_path = PathBuf::from(&ctx.root_folder.path);
            old_folder_path = ctx.target.folder_path.clone();
            relocation = self
                .plan_import_relocation(&ctx, &meta, &old_root_path, &old_folder_path)
                .await?;
            if let Some(new_sib_id) = relocation.as_ref().and_then(|r| r.replace_sibling_id)
                && new_sib_id != sib_id
            {
                tracing::warn!(
                    target_id = ctx.target.id,
                    expected_sibling = sib_id,
                    new_sibling = new_sib_id,
                    "Destination sibling changed while acquiring lock; skipping replace_existing relocation"
                );
                relocation = None;
            }
        }

        let naming_ctx = build_naming_context(&ctx, &matched_episodes, &meta, Some(orig_name));
        let ext = req
            .source_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("mkv");
        let proposed_rel = render_relative_path(&cfg, &ctx, &matched_episodes, &naming_ctx, ext);

        let root_path = relocation
            .as_ref()
            .map(|r| r.new_root_path.clone())
            .unwrap_or_else(|| old_root_path.clone());
        let dest_folder_rel = relocation
            .as_ref()
            .map(|r| r.new_folder_path.clone())
            .unwrap_or_else(|| old_folder_path.clone());
        let dest_folder_rel_for_sidecar = dest_folder_rel.clone();

        let superseded_entries =
            collect_superseded_entries(&ctx, &ep_ids_raw, req.replace_existing);
        let transfer_mode = resolve_transfer_mode(req.mode, cfg.use_hardlinks);
        let auto_cfg: AutomationSettings = self
            .config_store
            .get_json(CONFIG_KEY_AUTOMATION)
            .await
            .ok()
            .flatten()
            .map(|(_, v)| v)
            .unwrap_or_default();

        let prepared = prepare_and_transfer_import(PrepareTransferInput {
            root_path: root_path.clone(),
            old_root_path: old_root_path.clone(),
            old_folder_rel: old_folder_path.clone(),
            target_folder_rel: dest_folder_rel,
            proposed_rel,
            source_path: req.source_path.clone(),
            size_bytes,
            transfer_mode,
            superseded_entries,
            cfg: cfg.clone(),
            compiled_hygiene,
        })
        .await?;

        let copy_fallback_warning = transfer_mode == TransferMode::HardlinkOrCopy
            && prepared.disk_transfer.outcome == TransferOutcome::Copied
            && auto_cfg.warn_on_copy_fallback;
        if copy_fallback_warning {
            tracing::warn!(
                source_path = %req.source_path.display(),
                destination_path = %prepared.dest_abs.display(),
                version_target_id = ctx.target.id,
                media_item_id = ctx.media_item.id,
                "Hardlink failed and fell back to full file copy (verify download and library folders share the same filesystem/volume)"
            );
        }

        let is_upgrade = prepared.disk_transfer.outcome != TransferOutcome::AlreadyInPlace
            && !prepared.other_superseded_ids.is_empty();
        let dest_parent_str = prepared
            .dest_abs
            .parent()
            .unwrap_or(prepared.dest_abs.as_path())
            .to_string_lossy()
            .to_string();
        let refresh_dedup_key = hash_dedup_key("refresh", &dest_parent_str);
        let old_refresh_path_str = relocation.as_ref().map(|_| {
            resolve_target_base_dir(&old_root_path, &old_folder_path)
                .map(|(d, _)| d.to_string_lossy().to_string())
                .unwrap_or_else(|_| {
                    old_root_path
                        .join(&old_folder_path)
                        .to_string_lossy()
                        .to_string()
                })
        });
        let reloc_tx_info = relocation.as_ref().map(|r| {
            (
                r.new_library_id,
                r.new_root_folder_id,
                r.new_folder_path.clone(),
                r.new_label.clone(),
                r.rule_id.as_i64(),
                r.replace_sibling_id,
            )
        });
        let reloc_replace_files = relocation
            .as_ref()
            .map(|r| r.replace_sibling_files.clone())
            .unwrap_or_default();

        let effective_folder_path = prepared
            .updated_standalone_folder_path
            .clone()
            .unwrap_or(dest_folder_rel_for_sidecar);

        let commit_input = ImportCommitInput {
            target_id: ctx.target.id,
            media_item_id: ctx.media_item.id,
            old_library_id: ctx.target.library_id,
            library_id: reloc_tx_info
                .as_ref()
                .map(|(lid, ..)| *lid)
                .unwrap_or(ctx.target.library_id),
            item_title: ctx.media_item.title.clone(),
            final_rel_path: prepared.final_rel_path.clone(),
            size_bytes,
            ep_ids_raw: ep_ids_raw.clone(),
            primary_episode_id: matched_episodes.first().map(|e| e.id),
            superseded_ids: prepared.superseded_ids,
            replaced_rel_paths: prepared.replaced_rel_paths.clone(),
            extra_rel_paths: prepared.disk_transfer.extra_rel_paths.clone(),
            meta,
            edition_clean: naming_ctx.edition,
            orig_name_clean: clean_opt_len(Some(orig_name.to_string()), 512),
            req_source_title: clean_opt_len(req.source_title.clone(), 512)
                .unwrap_or_else(|| src_file_name.chars().take(512).collect()),
            protocol_str: req.protocol.map(|p| p.as_str().to_string()),
            indexer_name: clean_opt_len(req.indexer_name.clone(), 128),
            client_name: clean_opt_len(req.download_client_name.clone(), 128),
            tracked_download_id: req.tracked_download_id.map(TrackedDownloadId::as_i64),
            updated_standalone_folder_path: prepared.updated_standalone_folder_path,
            reloc_tx_info,
            old_refresh_path_str,
            dest_parent_str,
            refresh_dedup_key,
            is_upgrade,
            outcome: prepared.disk_transfer.outcome,
            copy_fallback_warning,
            profile,
            ruleset,
        };

        let (saved_row, history_id, reconciled_requests) = match self.commit_import_tx(commit_input).await {
            Ok(tuple) => tuple,
            Err(err) => {
                let rollback_failures = rollback_disk_transfer(
                    req.source_path.clone(),
                    prepared.dest_abs,
                    prepared.disk_transfer,
                )
                .await;
                return Err(append_rollback_warning(err, &rollback_failures));
            }
        };

        let extra_backups: Vec<(PathBuf, PathBuf)> = prepared
            .disk_transfer
            .extras
            .into_iter()
            .filter_map(|e| e.overwritten_backup)
            .collect();
        let retired = retire_import_files(RetireFilesInput {
            cfg: cfg.clone(),
            root_path: root_path.clone(),
            old_root_path,
            dest_abs: prepared.dest_abs.clone(),
            same_path_backup: prepared.disk_transfer.same_path_backup,
            extra_backups,
            replaced_abs_paths: prepared.replaced_abs_paths,
            reloc_replace_files,
        })
        .await;

        if cfg.metadata_nfo_enabled && !cfg.read_only_mode {
            write_import_nfo_sidecars(&cfg, &ctx, &matched_episodes, &root_path, &prepared.dest_abs)
                .await;
        }
        if cfg.metadata_artwork_enabled
            && !cfg.read_only_mode
            && let Some(ref artwork) = self.artwork
        {
            artwork
                .export_import_sidecars(
                    &cfg,
                    ctx.media_item.id,
                    &ctx.media_item.media_type,
                    &root_path,
                    &effective_folder_path,
                    Some(&prepared.dest_abs),
                )
                .await;
        }

        self.publish_import_events(
            ctx.media_item.id,
            &ctx.media_item.title,
            req.tracked_download_id,
            is_upgrade,
        );
        for ev in reconciled_requests {
            self.events.publish(ev);
        }

        let media_file = model_to_media_file_view(
            saved_row,
            ep_ids_raw.into_iter().map(EpisodeId::new).collect(),
        );

        Ok(ImportFileResult {
            media_file,
            destination_path: prepared.dest_abs,
            relative_path: prepared.final_rel_path,
            transfer_outcome: prepared.disk_transfer.outcome,
            is_upgrade,
            replaced_files: prepared.replaced_rel_paths,
            recycled_paths: retired,
            extra_files_imported: prepared.disk_transfer.extra_rel_paths,
            activity_history_id: history_id,
        })
    }

    async fn enforce_hygiene(
        &self,
        ctx: &TargetImportContext,
        req: &ImportFileRequest,
        compiled_hygiene: &CompiledHygienePolicy,
    ) -> Result<String, CoreError> {
        let src_str = req.source_path.to_string_lossy().to_string();
        let src_file_name = req
            .source_path
            .file_name()
            .and_then(|s| s.to_str())
            .map(str::to_string)
            .unwrap_or_else(|| src_str.clone());

        match compiled_hygiene.inspect(&[src_str.as_str()]) {
            HygieneVerdict::Clean => {
                if !marquee_domain::parser::is_video_file(&req.source_path) {
                    self.record_import_failed(
                        ctx,
                        req,
                        req.source_title.as_deref().unwrap_or(&src_file_name),
                        "not_a_video_file",
                        &src_str,
                    )
                    .await;
                    return Err(CoreError::validation(
                        format!(
                            "Source file '{}' is not a supported video file",
                            req.source_path.display()
                        ),
                        Some("source_path"),
                    ));
                }
                Ok(src_file_name)
            }
            HygieneVerdict::Blocked {
                reason,
                offending_file,
            } => {
                self.record_import_failed(
                    ctx,
                    req,
                    req.source_title.as_deref().unwrap_or(&src_file_name),
                    &reason,
                    &offending_file,
                )
                .await;
                Err(CoreError::validation(
                    format!("Import blocked by hygiene policy: {reason} ({offending_file})"),
                    Some("source_path"),
                ))
            }
            HygieneVerdict::PackedArchiveOnly => {
                self.record_import_failed(
                    ctx,
                    req,
                    req.source_title.as_deref().unwrap_or(&src_file_name),
                    "packed_archive_only",
                    &src_str,
                )
                .await;
                Err(CoreError::validation(
                    format!(
                        "Import blocked by hygiene policy: packed archive requires extraction ({src_str})"
                    ),
                    Some("source_path"),
                ))
            }
        }
    }

    async fn commit_import_tx(
        &self,
        input: ImportCommitInput,
    ) -> Result<(media_files::Model, ActivityHistoryId, Vec<DomainEvent>), CoreError> {
        let now = Utc::now().fixed_offset();
        let target_hooks = self.target_hooks.clone();
        self.db
            .write_tx(|tx| {
                let target_hooks = target_hooks.clone();
                Box::pin(async move {
                    let existing_same = media_files::Entity::find()
                        .filter(media_files::Column::VersionTargetId.eq(input.target_id))
                        .filter(media_files::Column::RelativePath.eq(&input.final_rel_path))
                        .one(tx)
                        .await?;

                    let saved = if let Some(row) = existing_same {
                        let mut active: media_files::ActiveModel = row.into();
                        apply_metadata_to_media_file(
                            &mut active,
                            input.size_bytes,
                            &input.meta,
                            input.edition_clean,
                            input.orig_name_clean,
                        );
                        active.update(tx).await?
                    } else {
                        let mut active = media_files::ActiveModel {
                            version_target_id: Set(input.target_id),
                            relative_path: Set(input.final_rel_path.clone()),
                            part_number: Set(None),
                            discovered_at: Set(now),
                            ..Default::default()
                        };
                        apply_metadata_to_media_file(
                            &mut active,
                            input.size_bytes,
                            &input.meta,
                            input.edition_clean,
                            input.orig_name_clean,
                        );
                        active.insert(tx).await?
                    };

                    media_file_episodes::Entity::delete_many()
                        .filter(media_file_episodes::Column::MediaFileId.eq(saved.id))
                        .exec(tx)
                        .await?;
                    for eid in &input.ep_ids_raw {
                        media_file_episodes::ActiveModel {
                            media_file_id: Set(saved.id),
                            episode_id: Set(*eid),
                        }
                        .insert(tx)
                        .await?;
                    }

                    let delete_ids: Vec<i64> = input
                        .superseded_ids
                        .into_iter()
                        .filter(|&id| id != saved.id)
                        .collect();
                    if !delete_ids.is_empty() {
                        media_files::Entity::delete_many()
                            .filter(media_files::Column::Id.is_in(delete_ids))
                            .exec(tx)
                            .await?;
                    }

                    let mut hook_events = Vec::new();
                    if let Some((
                        new_lib_id,
                        new_rf_id,
                        ref new_folder_path,
                        ref new_label,
                        rule_id,
                        replace_sib_id,
                    )) = input.reloc_tx_info
                    {
                        if let Some(rep_id) = replace_sib_id {
                            for hook in &target_hooks {
                                hook_events.extend(
                                    hook.on_target_replaced_tx(
                                        tx,
                                        VersionTargetId::new(rep_id),
                                        VersionTargetId::new(input.target_id),
                                        LibraryId::new(new_lib_id),
                                    )
                                    .await?,
                                );
                            }
                            version_targets::Entity::delete_by_id(rep_id)
                                .exec(tx)
                                .await?;
                        }
                        if let Some(target_row) =
                            version_targets::Entity::find_by_id(input.target_id)
                                .one(tx)
                                .await?
                        {
                            let mut active: version_targets::ActiveModel = target_row.into();
                            active.library_id = Set(new_lib_id);
                            active.root_folder_id = Set(new_rf_id);
                            active.folder_path = Set(input
                                .updated_standalone_folder_path
                                .clone()
                                .unwrap_or_else(|| new_folder_path.clone()));
                            active.label = Set(new_label.clone());
                            active.routed_by_rule_id = Set(Some(rule_id));
                            active.updated_at = Set(now);
                            active.update(tx).await?;
                        }
                    } else if let Some(ref new_folder_path) = input.updated_standalone_folder_path
                        && let Some(target_row) =
                            version_targets::Entity::find_by_id(input.target_id)
                                .one(tx)
                                .await?
                        && target_row.folder_path != *new_folder_path
                    {
                        let mut active: version_targets::ActiveModel = target_row.into();
                        active.folder_path = Set(new_folder_path.clone());
                        active.updated_at = Set(now);
                        active.update(tx).await?;
                    }

                    recompute_target_rollups(
                        tx,
                        VersionTargetId::new(input.target_id),
                        input.profile.as_ref(),
                        Some(input.ruleset.as_ref()),
                    )
                    .await?;

                    let event_type = if input.is_upgrade {
                        ActivityEventType::Upgraded
                    } else {
                        ActivityEventType::Imported
                    };
                    let mut details_map = json!({
                        "relative_path": input.final_rel_path,
                        "transfer_outcome": input.outcome,
                        "replaced_files": input.replaced_rel_paths,
                        "extra_files": input.extra_rel_paths,
                        "size_bytes": input.size_bytes,
                    });
                    if input.copy_fallback_warning
                        && let Some(obj) = details_map.as_object_mut()
                    {
                        obj.insert("copy_fallback_warning".to_string(), json!(true));
                        obj.insert(
                            "warning".to_string(),
                            json!("Hardlink failed and fell back to full file copy (different filesystems or mounts)"),
                        );
                    }
                    if let Some((new_lib_id, _, _, _, rule_id, replace_sib_id)) =
                        input.reloc_tx_info
                        && let Some(obj) = details_map.as_object_mut()
                    {
                        obj.insert(
                            "relocated_from_library_id".to_string(),
                            json!(input.old_library_id),
                        );
                        obj.insert("relocated_to_library_id".to_string(), json!(new_lib_id));
                        obj.insert("routed_by_rule_id".to_string(), json!(rule_id));
                        if let Some(rep_id) = replace_sib_id {
                            obj.insert("replaced_target_id".to_string(), json!(rep_id));
                        }
                    }

                    let history_row = activity_history::ActiveModel {
                        event_type: Set(event_type.as_str().to_string()),
                        media_item_id: Set(Some(input.media_item_id)),
                        version_target_id: Set(Some(input.target_id)),
                        episode_id: Set(input.primary_episode_id),
                        tracked_download_id: Set(input.tracked_download_id),
                        source_title: Set(input.req_source_title.clone()),
                        quality: Set(clean_opt_len(input.meta.quality_tier.clone(), 64)),
                        custom_format_score: Set(input.meta.custom_format_score),
                        protocol: Set(input.protocol_str.clone()),
                        indexer_name: Set(input.indexer_name),
                        download_client_name: Set(input.client_name),
                        details_json: Set(details_map.to_string()),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    if let Some(ref old_path_str) = input.old_refresh_path_str {
                        let old_dedup = hash_dedup_key("ms_refresh:delete", old_path_str);
                        OutboxDispatcher::enqueue_in_tx_debounced(
                            tx,
                            OutboxEventInput {
                                topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                                dedup_key: Some(old_dedup),
                                payload: json!({
                                    "event": "delete",
                                    "library_id": LibraryId::new(input.old_library_id),
                                    "media_item_id": MediaItemId::new(input.media_item_id),
                                    "version_target_id": VersionTargetId::new(input.target_id),
                                    "path": old_path_str,
                                }),
                            },
                            crate::outbox::MEDIA_SERVER_REFRESH_DEBOUNCE_SECS,
                        )
                        .await?;
                    }

                    OutboxDispatcher::enqueue_in_tx_debounced(
                        tx,
                        OutboxEventInput {
                            topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                            dedup_key: Some(input.refresh_dedup_key),
                            payload: json!({
                                "event": if input.is_upgrade { "upgrade" } else { "import" },
                                "library_id": LibraryId::new(input.library_id),
                                "media_item_id": MediaItemId::new(input.media_item_id),
                                "version_target_id": VersionTargetId::new(input.target_id),
                                "path": input.dest_parent_str,
                            }),
                        },
                        crate::outbox::MEDIA_SERVER_REFRESH_DEBOUNCE_SECS,
                    )
                    .await?;

                    OutboxDispatcher::enqueue_in_tx(
                        tx,
                        OutboxEventInput {
                            topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                            dedup_key: None,
                            payload: json!({
                                "event": if input.is_upgrade { "on_upgrade" } else { "on_import" },
                                "media_item_id": MediaItemId::new(input.media_item_id),
                                "version_target_id": VersionTargetId::new(input.target_id),
                                "title": input.item_title,
                                "source_title": input.req_source_title,
                                "quality": input.meta.quality_tier,
                                "is_upgrade": input.is_upgrade,
                                "relative_path": input.final_rel_path,
                            }),
                        },
                    )
                    .await?;

                    for hook in &target_hooks {
                        hook_events.extend(
                            hook.on_target_changed_tx(tx, VersionTargetId::new(input.target_id))
                                .await?,
                        );
                    }

                    Ok::<_, CoreError>((
                        saved,
                        ActivityHistoryId::new(history_row.id),
                        hook_events,
                    ))
                })
            })
            .await
    }

    fn publish_import_events(
        &self,
        media_item_id: i64,
        item_title: &str,
        tracked_download_id: Option<TrackedDownloadId>,
        is_upgrade: bool,
    ) {
        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: MediaItemId::new(media_item_id),
            reason: if is_upgrade {
                "media.upgraded".to_string()
            } else {
                "media.imported".to_string()
            },
        });

        if let Some(td_id) = tracked_download_id {
            self.events.publish(DomainEvent::DownloadImported {
                tracked_download_id: td_id,
                media_item_id: Some(MediaItemId::new(media_item_id)),
                title: item_title.to_string(),
                is_upgrade,
            });
        }
    }
}

async fn validate_source_file(
    source_path: &Path,
    data_dir: Option<&Path>,
) -> Result<i64, CoreError> {
    let raw = source_path.to_string_lossy();
    if raw.trim().is_empty() || raw.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "source_path must be a non-empty path without control characters",
            Some("source_path"),
        ));
    }
    if !source_path.is_absolute() {
        return Err(CoreError::validation(
            format!("Source path '{}' must be an absolute path", source_path.display()),
            Some("source_path"),
        ));
    }
    if raw.split(['/', '\\']).any(|seg| seg == "..")
        || source_path
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(CoreError::validation(
            "source_path must not contain '..' traversal segments",
            Some("source_path"),
        ));
    }

    let check_path = source_path.to_path_buf();
    let check_data_dir = data_dir.map(Path::to_path_buf);
    tokio::task::spawn_blocking(move || {
        if is_forbidden_system_path(&check_path) {
            return Err(CoreError::validation(
                format!(
                    "Importing from protected system path '{}' is not permitted",
                    check_path.display()
                ),
                Some("source_path"),
            ));
        }
        reject_ancestor_symlinks_for_field(&check_path, "source_path")?;
        if let Some(ref dd) = check_data_dir
            && is_within_data_dir(&check_path, dd)
        {
            return Err(CoreError::validation(
                format!(
                    "Importing files from Marquee's data directory '{}' is not permitted",
                    check_path.display()
                ),
                Some("source_path"),
            ));
        }
        Ok(())
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("source path check panicked: {e}")))??;

    let src_meta = tokio::fs::symlink_metadata(source_path).await.map_err(|e| {
        CoreError::validation(
            format!(
                "Source file '{}' is not accessible: {e}",
                source_path.display()
            ),
            Some("source_path"),
        )
    })?;
    if src_meta.file_type().is_symlink() || !src_meta.file_type().is_file() {
        return Err(CoreError::validation(
            format!(
                "Source path '{}' must be an existing regular file",
                source_path.display()
            ),
            Some("source_path"),
        ));
    }
    if src_meta.len() == 0 {
        return Err(CoreError::validation(
            format!(
                "Source file '{}' is empty (0 bytes) and cannot be imported",
                source_path.display()
            ),
            Some("source_path"),
        ));
    }

    if let Ok(canon) = tokio::fs::canonicalize(source_path).await {
        if is_forbidden_system_path(&canon) {
            return Err(CoreError::validation(
                format!(
                    "Importing from protected system path '{}' is not permitted",
                    source_path.display()
                ),
                Some("source_path"),
            ));
        }
        if let Some(dd) = data_dir
            && is_within_data_dir(&canon, dd)
        {
            return Err(CoreError::validation(
                format!(
                    "Importing files from Marquee's data directory '{}' is not permitted",
                    source_path.display()
                ),
                Some("source_path"),
            ));
        }
    }

    Ok(i64::try_from(src_meta.len()).unwrap_or(i64::MAX))
}

fn resolve_matched_episodes(
    ctx: &TargetImportContext,
    episode_ids: &[EpisodeId],
) -> Result<(Vec<i64>, Vec<episodes::Model>), CoreError> {
    let ep_ids_raw: Vec<i64> = episode_ids
        .iter()
        .map(|e| e.as_i64())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    if ctx.media_item.media_type == "movie" {
        if !ep_ids_raw.is_empty() {
            return Err(CoreError::validation(
                "Movie imports cannot specify episode_ids",
                Some("episode_ids"),
            ));
        }
        return Ok((ep_ids_raw, Vec::new()));
    }

    if ep_ids_raw.is_empty() {
        return Err(CoreError::validation(
            "Series/anime imports must specify at least one episode_id",
            Some("episode_ids"),
        ));
    }
    let by_id: HashMap<i64, &episodes::Model> =
        ctx.item_episodes.iter().map(|e| (e.id, e)).collect();
    let mut matched = Vec::with_capacity(ep_ids_raw.len());
    for eid in &ep_ids_raw {
        let Some(ep) = by_id.get(eid) else {
            return Err(CoreError::validation(
                format!(
                    "Episode {} does not belong to media item {}",
                    eid, ctx.media_item.id
                ),
                Some("episode_ids"),
            ));
        };
        matched.push((*ep).clone());
    }
    matched.sort_by_key(|e| (e.season_number, e.episode_number, e.id));
    Ok((ep_ids_raw, matched))
}

fn collect_superseded_entries(
    ctx: &TargetImportContext,
    ep_ids_raw: &[i64],
    replace_existing: bool,
) -> Vec<(i64, String)> {
    if !replace_existing {
        return Vec::new();
    }
    if ctx.media_item.media_type == "movie" {
        return ctx
            .existing_files
            .iter()
            .map(|f| (f.id, f.relative_path.clone()))
            .collect();
    }
    let req_ep_set: HashSet<i64> = ep_ids_raw.iter().copied().collect();
    ctx.existing_files
        .iter()
        .filter(|f| {
            ctx.file_ep_map
                .get(&f.id)
                .is_some_and(|eps| !eps.is_empty() && eps.iter().all(|id| req_ep_set.contains(id)))
        })
        .map(|f| (f.id, f.relative_path.clone()))
        .collect()
}

fn resolve_transfer_mode(mode: ImportMode, use_hardlinks: bool) -> TransferMode {
    match mode {
        ImportMode::Auto => {
            if use_hardlinks {
                TransferMode::HardlinkOrCopy
            } else {
                TransferMode::Move
            }
        }
        ImportMode::HardlinkOrCopy => TransferMode::HardlinkOrCopy,
        ImportMode::Copy => TransferMode::Copy,
        ImportMode::Move => TransferMode::Move,
    }
}

fn apply_metadata_to_media_file(
    active: &mut media_files::ActiveModel,
    size_bytes: i64,
    meta: &ExtractedFileMetadata,
    edition_clean: Option<String>,
    orig_name_clean: Option<String>,
) {
    active.size_bytes = Set(size_bytes);
    active.resolution = Set(clean_opt_len(meta.resolution.clone(), 32));
    active.video_codec = Set(clean_opt_len(meta.video_codec.clone(), 32));
    active.hdr_format = Set(clean_opt_len(meta.hdr_format.clone(), 32));
    active.audio_codec = Set(clean_opt_len(meta.audio_codec.clone(), 32));
    active.audio_channels = Set(clean_opt_len(meta.audio_channels.clone(), 16));
    active.audio_languages = Set(clean_opt_len(meta.audio_languages_csv.clone(), 255));
    active.subtitle_languages = Set(clean_opt_len(meta.subtitle_languages_csv.clone(), 255));
    active.release_group = Set(clean_opt_len(meta.release_group.clone(), 64));
    active.quality_source = Set(clean_opt_len(meta.quality_source.clone(), 32));
    active.quality_tier = Set(clean_opt_len(meta.quality_tier.clone(), 64));
    active.custom_format_score = Set(meta.custom_format_score);
    active.edition = Set(clean_opt_len(edition_clean, 128));
    active.original_filename = Set(orig_name_clean);
    active.revision = Set(clean_opt_len(meta.revision.clone(), 32));
    active.media_info_json = Set(meta.media_info_json.clone());
}

async fn write_import_nfo_sidecars(
    cfg: &marquee_domain::naming::MediaManagementConfig,
    ctx: &TargetImportContext,
    matched_episodes: &[episodes::Model],
    root_path: &Path,
    dest_abs: &Path,
) {
    let mut tmdb_id = None;
    let mut tvdb_id = None;
    let mut imdb_id = None;
    for ext in &ctx.external_ids {
        match ext.provider.as_str() {
            "tmdb_movie" | "tmdb_tv" => tmdb_id = ext.external_id.parse::<i32>().ok(),
            "tvdb" => tvdb_id = ext.external_id.parse::<i32>().ok(),
            "imdb" => imdb_id = Some(ext.external_id.clone()),
            _ => {}
        }
    }

    let mut writes: Vec<(PathBuf, String)> = Vec::new();
    if ctx.media_item.media_type == "movie" {
        if cfg.metadata_nfo_movies {
            let xml = super::nfo::render_movie_nfo(
                &ctx.media_item.title,
                ctx.media_item.year,
                ctx.media_item.overview.as_deref(),
                ctx.media_item.content_rating.as_deref(),
                ctx.media_item.runtime_mins,
                tmdb_id,
                imdb_id.as_deref(),
            );
            writes.push((dest_abs.with_extension("nfo"), xml));
        }
    } else {
        if cfg.metadata_nfo_series
            && let Ok((target_dir, is_standalone)) =
                resolve_target_base_dir(root_path, &ctx.target.folder_path)
            && !is_standalone
        {
            let tvshow_nfo = target_dir.join("tvshow.nfo");
            let xml = super::nfo::render_tvshow_nfo(
                &ctx.media_item.title,
                ctx.media_item.year,
                ctx.media_item.overview.as_deref(),
                ctx.media_item.content_rating.as_deref(),
                tmdb_id,
                tvdb_id,
                imdb_id.as_deref(),
            );
            writes.push((tvshow_nfo, xml));
        }
        if cfg.metadata_nfo_episodes
            && let Some(ep) = matched_episodes.first()
        {
            let xml = super::nfo::render_episode_nfo(
                ep.title.as_deref(),
                ep.season_number,
                ep.episode_number,
                ep.air_date.as_deref(),
                ep.overview.as_deref(),
            );
            writes.push((dest_abs.with_extension("nfo"), xml));
        }
    }

    if writes.is_empty() {
        return;
    }
    let root_buf = root_path.to_path_buf();
    let perms_owned = cfg
        .set_permissions
        .then(|| (cfg.chmod_folder.clone(), cfg.chmod_file.clone()));
    let chown_group_owned = cfg
        .chown_group
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let _ = tokio::task::spawn_blocking(move || {
        let perms = perms_owned
            .as_ref()
            .map(|(d, f)| (d.as_str(), f.as_str()));
        for (path, xml) in writes {
            if let Err(err) = super::nfo::write_nfo_atomic(
                &root_buf,
                &path,
                &xml,
                perms,
                chown_group_owned.as_deref(),
            ) {
                tracing::warn!(
                    nfo_path = %path.display(),
                    error = %err,
                    "Failed writing sidecar NFO file (import succeeded)"
                );
            }
        }
    })
    .await;
}

#[derive(Debug, PartialEq, Eq)]
enum ProbeVerdictError {
    Corrupt(&'static str),
    Transient(String),
}

fn evaluate_ffprobe_verdict(
    res: Result<ProbedMediaInfo, ProbeError>,
) -> Result<Option<ProbedMediaInfo>, ProbeVerdictError> {
    match res {
        Ok(info) => {
            if info.video_codec.is_none() || info.resolution.is_none() {
                Err(ProbeVerdictError::Corrupt(
                    "ffprobe found no playable video stream (corrupt or audio-only file)",
                ))
            } else {
                Ok(Some(info))
            }
        }
        Err(ProbeError::NotInstalled) => Ok(None),
        Err(ProbeError::CorruptOrUnplayable { .. }) => Err(ProbeVerdictError::Corrupt(
            "failed ffprobe media verification (corrupt, truncated, or unplayable video)",
        )),
        Err(
            err @ (ProbeError::Timeout
            | ProbeError::OutputTooLarge
            | ProbeError::Io(_)
            | ProbeError::NotARegularFile),
        ) => Err(ProbeVerdictError::Transient(err.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn validate_source_file_rejects_zero_byte_files() {
        let tmp = tempfile::tempdir().unwrap();
        let empty_file = tmp.path().join("Empty.Movie.2025.mkv");
        std::fs::write(&empty_file, b"").unwrap();

        let err = validate_source_file(&empty_file, None).await.unwrap_err();
        assert!(
            matches!(err, CoreError::Validation { .. }),
            "expected validation error for 0-byte file, got {err:?}"
        );
        assert!(err.to_string().contains("0 bytes"));

        let non_empty = tmp.path().join("Valid.Movie.2025.mkv");
        std::fs::write(&non_empty, b"video").unwrap();
        assert_eq!(validate_source_file(&non_empty, None).await.unwrap(), 5);
    }

    #[test]
    fn evaluate_ffprobe_verdict_distinguishes_missing_binary_transient_and_corrupt_media() {
        // ffprobe binary not installed -> gracefully allow import without probed metadata.
        assert!(evaluate_ffprobe_verdict(Err(ProbeError::NotInstalled)).unwrap().is_none());

        // Timeouts, stdout caps, and transient I/O errors must NEVER be classified as corrupt.
        assert!(matches!(
            evaluate_ffprobe_verdict(Err(ProbeError::Timeout)),
            Err(ProbeVerdictError::Transient(_))
        ));
        assert!(matches!(
            evaluate_ffprobe_verdict(Err(ProbeError::OutputTooLarge)),
            Err(ProbeVerdictError::Transient(_))
        ));
        assert!(matches!(
            evaluate_ffprobe_verdict(Err(ProbeError::Io("EBUSY".into()))),
            Err(ProbeVerdictError::Transient(_))
        ));

        // Corrupt/unplayable exit code -> Corrupt.
        assert!(matches!(
            evaluate_ffprobe_verdict(Err(ProbeError::CorruptOrUnplayable {
                exit_code: Some(1),
                reason: "bad container".into(),
            })),
            Err(ProbeVerdictError::Corrupt(_))
        ));

        // Valid video codec with missing/0x0 resolution -> Corrupt.
        let zero_res = ProbedMediaInfo {
            video_codec: Some("HEVC".to_string()),
            resolution: None,
            ..Default::default()
        };
        assert!(matches!(
            evaluate_ffprobe_verdict(Ok(zero_res)),
            Err(ProbeVerdictError::Corrupt(_))
        ));

        // Audio-only stream -> Corrupt.
        let no_video = ProbedMediaInfo {
            audio_codec: Some("AAC".to_string()),
            ..Default::default()
        };
        assert!(matches!(
            evaluate_ffprobe_verdict(Ok(no_video)),
            Err(ProbeVerdictError::Corrupt(_))
        ));

        // Valid video stream -> accepted.
        let valid = ProbedMediaInfo {
            resolution: Some("1080p".to_string()),
            video_codec: Some("HEVC".to_string()),
            ..Default::default()
        };
        assert!(evaluate_ffprobe_verdict(Ok(valid)).unwrap().is_some());
    }
}
