//! End-to-end single-file import orchestration (`ImportService::import_file`).
//!
//! Owns `ImportService::import_file`, per-target locking, relocation gating, optional `ffprobe`
//! inspection, and post-commit sidecar/event dispatch. Delegates validation/hygiene to
//! `import_flow::validation`, atomic DB commits to `import_flow::commit`, blocking disk transfers
//! to `importer::transfer`, and NFO export to `importer::nfo`.
//! Invariants: honors Read-Only Safe Mode, skips single-hop movie relocation when importing a
//! non-replacing file onto an already-populated movie target, and runs ffprobe/disk I/O outside TXs.

mod commit;
mod validation;

use std::path::PathBuf;

use marquee_domain::hygiene::CompiledHygienePolicy;
use marquee_domain::{EpisodeId, MediaFileId, QualityProfileId, TrackedDownloadId, VersionTargetId};
use sea_orm::EntityTrait;

use self::commit::ImportCommitInput;
use self::validation::{
    ProbeVerdictError, collect_superseded_entries, evaluate_ffprobe_verdict,
    resolve_matched_episodes, resolve_transfer_mode, validate_source_file,
};
use super::naming::{
    build_naming_context, clean_opt_len, model_to_media_file_view, render_relative_path,
};
use super::nfo::write_import_nfo_sidecars;
use super::relocation::ImportRelocationPlan;
use super::transfer::{
    PrepareTransferInput, RetireFilesInput, append_rollback_warning, prepare_and_transfer_import,
    retire_import_files, rollback_disk_transfer,
};
use super::{ImportFileRequest, ImportFileResult, ImportService, TargetImportContext};
use crate::error::CoreError;
use crate::media_fs::{
    FileScoreExtra, TransferMode, TransferOutcome, extract_file_metadata_with_extra,
    hash_dedup_key, load_hygiene_policy, load_media_management_config,
};
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

/// Returns `false` when a non-replacing import targets a movie that already has files,
/// preventing an extra/alternate file from relocating the existing target directory.
pub(super) fn should_attempt_import_relocation(
    ctx: &TargetImportContext,
    replace_existing: bool,
) -> bool {
    ctx.media_item.media_type != "movie" || replace_existing || ctx.existing_files.is_empty()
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

        let mut size_bytes =
            validate_source_file(&req.source_path, self.data_dir.as_deref()).await?;
        let mut ctx = self.load_target_context(req.version_target_id).await?;
        if let Some(td_id) = req.tracked_download_id {
            let conn = self.db.read().conn();
            let td = marquee_db::entities::tracked_downloads::Entity::find_by_id(td_id.as_i64())
                .one(conn)
                .await?
                .ok_or_else(|| {
                    CoreError::NotFound(format!("Tracked download {} not found", td_id.as_i64()))
                })?;
            if td.media_item_id.is_some_and(|mid| mid != ctx.media_item.id) {
                return Err(CoreError::validation(
                    format!(
                        "Tracked download {} belongs to a different media item",
                        td_id.as_i64()
                    ),
                    Some("tracked_download_id"),
                ));
            }
            if let Some(tid) = td.version_target_id
                && tid != ctx.target.id
            {
                let same_media_item = marquee_db::entities::version_targets::Entity::find_by_id(tid)
                    .one(conn)
                    .await?
                    .is_some_and(|t| t.media_item_id == ctx.media_item.id);
                if !same_media_item {
                    return Err(CoreError::validation(
                        format!(
                            "Tracked download {} belongs to a target for a different media item",
                            td_id.as_i64()
                        ),
                        Some("tracked_download_id"),
                    ));
                }
            }
        }
        let compiled_hygiene = CompiledHygienePolicy::compile(&hygiene);
        let src_file_name = self.enforce_hygiene(&ctx, &req, &compiled_hygiene).await?;

        let (mut ep_ids_raw, mut matched_episodes) =
            resolve_matched_episodes(&ctx, &req.episode_ids)?;

        let mut profile = match ctx.target.quality_profile_id {
            Some(pid) => Some(
                self.quality
                    .get_effective_domain_profile(QualityProfileId::new(pid))
                    .await?,
            ),
            None => None,
        };
        let ruleset = self.quality.compiled_ruleset().await?;
        let bad_groups = self.quality.active_bad_groups().await;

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
        let file_runtime_mins =
            resolve_import_runtime_mins(&matched_episodes, ctx.media_item.runtime_mins);
        let eff_profile = profile.as_ref().map(|p| {
            marquee_domain::quality::effective_profile_for_target_language(
                p,
                ctx.target.preferred_language.as_deref(),
            )
        });
        let mut meta = extract_file_metadata_with_extra(
            &src_file_name,
            Some(orig_name),
            size_bytes,
            file_runtime_mins,
            ctx.media_item.original_language.as_deref(),
            &[],
            ctx.media_item.year,
            probed.as_ref(),
            eff_profile.as_deref(),
            Some(ruleset.as_ref()),
            FileScoreExtra {
                community_bad_groups: &bad_groups,
                is_anime_content: ctx.is_anime_content,
                is_daily_series: ctx
                    .series_detail
                    .as_ref()
                    .is_some_and(|sd| sd.series_type.eq_ignore_ascii_case("daily")),
                fallback_provenance: None,
            },
        );

        let mut old_root_path = PathBuf::from(&ctx.root_folder.path);
        let mut old_folder_path = ctx.target.folder_path.clone();

        let mut relocation: Option<ImportRelocationPlan> =
            if should_attempt_import_relocation(&ctx, req.replace_existing) {
                self.plan_import_relocation(&ctx, &meta, &old_root_path, &old_folder_path)
                    .await?
            } else {
                None
            };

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
                        .get_effective_domain_profile(QualityProfileId::new(pid))
                        .await?,
                ),
                None => None,
            };
            let re_file_runtime_mins =
                resolve_import_runtime_mins(&matched_episodes, ctx.media_item.runtime_mins);
            let re_eff_profile = profile.as_ref().map(|p| {
                marquee_domain::quality::effective_profile_for_target_language(
                    p,
                    ctx.target.preferred_language.as_deref(),
                )
            });
            meta = extract_file_metadata_with_extra(
                &src_file_name,
                Some(orig_name),
                size_bytes,
                re_file_runtime_mins,
                ctx.media_item.original_language.as_deref(),
                &[],
                ctx.media_item.year,
                probed.as_ref(),
                re_eff_profile.as_deref(),
                Some(ruleset.as_ref()),
                FileScoreExtra {
                    community_bad_groups: &bad_groups,
                    is_anime_content: ctx.is_anime_content,
                    is_daily_series: ctx
                        .series_detail
                        .as_ref()
                        .is_some_and(|sd| sd.series_type.eq_ignore_ascii_case("daily")),
                    fallback_provenance: None,
                },
            );
            old_root_path = PathBuf::from(&ctx.root_folder.path);
            old_folder_path = ctx.target.folder_path.clone();
            relocation = if should_attempt_import_relocation(&ctx, req.replace_existing) {
                self.plan_import_relocation(&ctx, &meta, &old_root_path, &old_folder_path)
                    .await?
            } else {
                None
            };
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

        let replace_sibling_paths: Vec<PathBuf> = relocation
            .as_ref()
            .map(|r| {
                r.replace_sibling_files
                    .iter()
                    .map(|(abs, _)| abs.clone())
                    .collect()
            })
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
            replace_sibling_paths,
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

        let had_overlapping_ep = req.replace_existing
            && ctx.media_item.media_type != "movie"
            && ctx.existing_files.iter().any(|f| {
                ctx.file_ep_map
                    .get(&f.id)
                    .is_some_and(|eps| eps.iter().any(|e| ep_ids_raw.contains(e)))
            });
        let is_upgrade = prepared.disk_transfer.outcome != TransferOutcome::AlreadyInPlace
            && (!prepared.other_superseded_ids.is_empty() || had_overlapping_ep);
        let dest_parent_str = prepared
            .dest_abs
            .parent()
            .unwrap_or(prepared.dest_abs.as_path())
            .to_string_lossy()
            .to_string();
        let refresh_dedup_key = hash_dedup_key("refresh", &dest_parent_str);
        let old_refresh_path_str = if relocation.is_some() {
            let rp = old_root_path.clone();
            let fp = old_folder_path.clone();
            Some(
                crate::media_fs::resolve_target_base_dir_async(rp, fp)
                    .await
                    .map(|(d, _)| d.to_string_lossy().to_string())
                    .unwrap_or_else(|_| {
                        old_root_path
                            .join(&old_folder_path)
                            .to_string_lossy()
                            .to_string()
                    }),
            )
        } else {
            None
        };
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
            replace_existing: req.replace_existing,
            replaced_rel_paths: prepared.replaced_rel_paths.clone(),
            extra_rel_paths: prepared.disk_transfer.extra_rel_paths.clone(),
            meta,
            edition_clean: naming_ctx.edition,
            orig_name_clean: clean_opt_len(Some(orig_name.to_string()), 512),
            source_path: req.source_path.to_string_lossy().into_owned(),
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

        let (saved_row, history_id, reconciled_requests) =
            match self.commit_import_tx(commit_input).await {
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
        let imported_file_id = MediaFileId::new(saved_row.id);
        for hook in &self.file_hooks {
            hook.after_file_imported(req.version_target_id, imported_file_id, is_upgrade)
                .await;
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
}

/// Sums positive per-episode runtimes across `matched_episodes` (falling back to
/// `fallback_item_runtime` per episode) so full-file MB/min checks account for double-length
/// premieres and multi-episode files without dividing `size_bytes`.
pub(super) fn resolve_import_runtime_mins(
    matched_episodes: &[marquee_db::entities::episodes::Model],
    fallback_item_runtime: Option<i32>,
) -> Option<i32> {
    if matched_episodes.is_empty() {
        return fallback_item_runtime;
    }
    let fallback = fallback_item_runtime.filter(|&m| m > 0);
    let mut sum: i64 = 0;
    let mut any = false;
    for ep in matched_episodes {
        if let Some(mins) = ep.runtime_mins.filter(|&m| m > 0).or(fallback) {
            sum += i64::from(mins);
            any = true;
        }
    }
    if any {
        i32::try_from(sum)
            .ok()
            .filter(|&m| m > 0)
            .or(fallback_item_runtime)
    } else {
        fallback_item_runtime
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use marquee_db::entities::{media_files, media_items, root_folders, version_targets};
    use std::collections::HashMap;

    fn movie_ctx_with_files(count: usize) -> TargetImportContext {
        let now = Utc::now().fixed_offset();
        let existing_files = (0..count)
            .map(|i| media_files::Model {
                id: (i + 1) as i64,
                version_target_id: 1,
                relative_path: format!("Movie ({i}).mkv"),
                size_bytes: 1000,
                resolution: Some("1080p".into()),
                video_codec: None,
                hdr_format: None,
                audio_codec: None,
                audio_channels: None,
                audio_languages: None,
                subtitle_languages: None,
                release_group: None,
                quality_source: None,
                quality_tier: None,
                custom_format_score: None,
                edition: None,
                original_filename: None,
                indexer_flags_json: None,
                revision: None,
                part_number: None,
                media_info_json: None,
                discovered_at: now,
            })
            .collect();
        TargetImportContext {
            target: version_targets::Model {
                id: 1,
                media_item_id: 1,
                library_id: 1,
                root_folder_id: 1,
                label: "Default".into(),
                folder_path: "Movie (2025)".into(),
                quality_profile_id: None,
                monitored: true,
                monitor_preset: "all".into(),
                monitor_new_items: "all".into(),
                edition: None,
                preferred_language: None,
                minimum_availability: "released".into(),
                use_season_folders: false,
                source_kind: "manual".into(),
                file_count: count as i32,
                total_size_bytes: 0,
                monitored_episode_count: 0,
                available_episode_count: 0,
                missing_monitored_count: 0,
                best_resolution: None,
                best_hdr: None,
                cutoff_met: false,
                last_searched_at: None,
                routing_mode: "manual".into(),
                routed_by_rule_id: None,
                created_at: now,
                updated_at: now,
            },
            root_folder: root_folders::Model {
                id: 1,
                library_id: 1,
                path: "/media/movies".into(),
                is_default: true,
                created_at: now,
            },
            media_item: media_items::Model {
                id: 1,
                media_type: "movie".into(),
                title: "Movie".into(),
                original_title: None,
                sort_title: "movie".into(),
                year: Some(2025),
                overview: None,
                status: "released".into(),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: Some(100),
                content_rating: None,
                tmdb_rating: None,
                tmdb_votes: None,
                imdb_rating: None,
                imdb_votes: None,
                original_language: None,
                collection_id: None,
                last_metadata_sync_at: None,
                metadata_refresh_failed_at: None,
                created_at: now,
                updated_at: now,
            },
            series_detail: None,
            is_anime_content: false,
            collection_name: None,
            original_title: None,
            external_ids: vec![],
            item_episodes: vec![],
            existing_files,
            file_ep_map: HashMap::new(),
            sibling_target_count: 1,
        }
    }

    #[test]
    fn non_replacing_movie_import_skips_relocation_when_target_already_has_files() {
        let empty = movie_ctx_with_files(0);
        let populated = movie_ctx_with_files(1);
        assert!(should_attempt_import_relocation(&empty, false));
        assert!(should_attempt_import_relocation(&populated, true));
        assert!(!should_attempt_import_relocation(&populated, false));
    }

    #[test]
    fn resolve_import_runtime_mins_sums_multi_episode_and_double_length_runtimes() {
        let mk_ep = |id: i64, runtime_mins: Option<i32>| marquee_db::entities::episodes::Model {
            id,
            media_item_id: 1,
            season_id: 1,
            season_number: 1,
            episode_number: id as i32,
            absolute_number: None,
            scene_season_number: None,
            scene_episode_number: None,
            scene_absolute_number: None,
            tvdb_id: None,
            title: None,
            overview: None,
            air_date: None,
            air_timestamp: None,
            runtime_mins,
        };
        assert_eq!(resolve_import_runtime_mins(&[], Some(45)), Some(45));
        assert_eq!(resolve_import_runtime_mins(&[mk_ep(1, Some(90))], Some(45)), Some(90));
        assert_eq!(
            resolve_import_runtime_mins(&[mk_ep(1, Some(45)), mk_ep(2, Some(60))], Some(42)),
            Some(105)
        );
        assert_eq!(
            resolve_import_runtime_mins(&[mk_ep(1, Some(90)), mk_ep(2, None)], Some(45)),
            Some(135)
        );
    }
}
