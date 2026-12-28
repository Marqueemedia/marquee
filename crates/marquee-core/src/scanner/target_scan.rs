//! Single-target filesystem scan, concurrent `ffprobe` metadata extraction, and DB reconciliation.
//!
//! Owns per-target lock acquisition, `TargetScanContext`, concurrent `ffprobe` execution, and
//! commit orchestration with rollup recomputation and `TargetLifecycleHook` notifications.
//! Does *not* own mount/sentinel safety probes (`scanner::fs_guard`) or batched SQL upsert/prune
//! helpers (`scanner::persistence`).
//! Invariants: filesystem walks and `ffprobe` run strictly outside DB write transactions; reuses
//! `ScanSessionCache` when invoked from a library scan to avoid per-target `ffprobe -version` spawns.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use chrono::Utc;
use futures::stream::{self, StreamExt};
use marquee_db::PgLockExt;
use marquee_db::entities::{
    episodes, media_file_episodes, media_files, media_items, root_folders,
    version_target_episodes, version_targets,
};
use marquee_db::rollups::recompute_target_rollups;
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::parser::{is_suspect_release_group, parse_release_name};
use marquee_domain::quality::{CompiledRuleset, QualityProfile};
use marquee_domain::{EpisodeId, MediaItemId, QualityProfileId, VersionTargetId};
use marquee_integrations::mediainfo::ProbedMediaInfo;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set,
};
use tokio_util::sync::CancellationToken;

use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::media_fs::{extract_file_metadata, load_media_management_config};

use super::discovery::{
    discover_video_files_in_dir, extract_movie_part_number, match_episodes_for_file,
};
use super::fs_guard::{TargetFsStatus, resolve_target_scan_fs};
use super::persistence::{
    PendingScanFile, collect_pruned_files, prune_target_media_files_in_tx,
    upsert_target_media_files_in_tx,
};
use super::types::{DiscoveredVideoFile, ScanOptions, ScanSessionCache, TargetScanReport};
use super::{
    SCAN_DB_BATCH_CHUNK, ScannerService, is_probe_failed_sentinel, make_probe_failed_sentinel,
    should_retry_probe_failed,
};

const MAX_CONCURRENT_TARGET_PROBES: usize = 16;

pub(super) struct TargetScanContext {
    pub(super) target: version_targets::Model,
    pub(super) root_folder: root_folders::Model,
    pub(super) media_item: media_items::Model,
    pub(super) existing_files: Vec<media_files::Model>,
    pub(super) file_ep_map: HashMap<i64, Vec<EpisodeId>>,
    pub(super) item_episodes: Vec<episodes::Model>,
    pub(super) sibling_owned_paths: HashSet<String>,
}

struct PreparedProbeItem {
    file: DiscoveredVideoFile,
    existing_idx: Option<usize>,
    source_name: String,
    matched_episode_ids: Vec<i64>,
}

impl ScannerService {
    pub async fn scan_target(
        &self,
        target_id: VersionTargetId,
        opts: ScanOptions,
        cancel: CancellationToken,
    ) -> Result<TargetScanReport, CoreError> {
        let (report, _warnings) = self.scan_target_inner(target_id, opts, cancel, None).await?;
        Ok(report)
    }

    pub(super) async fn scan_target_inner(
        &self,
        target_id: VersionTargetId,
        opts: ScanOptions,
        cancel: CancellationToken,
        session: Option<&ScanSessionCache>,
    ) -> Result<(TargetScanReport, Vec<String>), CoreError> {
        let _target_lock = self.target_locks.lock_target(target_id).await;

        let ctx = self.load_target_scan_context(target_id).await?;
        let owned_cfg;
        let cfg = if let Some(s) = session {
            &s.cfg
        } else {
            owned_cfg = load_media_management_config(&self.config_store).await?;
            &owned_cfg
        };
        let profile = match ctx.target.quality_profile_id {
            Some(pid) => {
                if let Some(cached) = session.and_then(|s| s.profiles_by_id.get(&pid)) {
                    Some(cached.clone())
                } else {
                    Some(
                        self.quality
                            .get_domain_profile(QualityProfileId::new(pid))
                            .await?,
                    )
                }
            }
            None => None,
        };
        let ruleset = if let Some(s) = session {
            Arc::clone(&s.ruleset)
        } else {
            self.quality.compiled_ruleset().await?
        };

        let mut report = TargetScanReport {
            target_id,
            media_item_id: MediaItemId::new(ctx.media_item.id),
            files_scanned: 0,
            files_added: 0,
            files_updated: 0,
            files_unchanged: 0,
            files_probed: 0,
            files_pruned: 0,
            unmapped_video_files: Vec::new(),
        };
        let mut warnings = Vec::new();

        let root_path = PathBuf::from(&ctx.root_folder.path);
        let recycle_bin = cfg.recycle_bin_path.as_deref().map(PathBuf::from);
        let cached_root_is_empty = session
            .and_then(|s| s.root_is_empty.get(&ctx.root_folder.id).copied());
        let fs_res = resolve_target_scan_fs(
            root_path.clone(),
            ctx.target.folder_path.clone(),
            recycle_bin.clone(),
            cached_root_is_empty,
        )
        .await?;

        let mut can_prune =
            opts.prune_missing && !(fs_res.root_is_empty && !ctx.existing_files.is_empty());

        match fs_res.target_status {
            TargetFsStatus::Inaccessible(reason) => {
                tracing::warn!(
                    target_id = %target_id,
                    folder = %ctx.target.folder_path,
                    error = %reason,
                    "aborting target scan with zero pruning due to filesystem/mount error"
                );
                warnings.push(format!(
                    "Target {} ('{}') inaccessible ({reason}); aborted scan with zero pruning",
                    target_id, ctx.target.label
                ));
                return Ok((report, warnings));
            }
            TargetFsStatus::NotFound => {
                if can_prune && !ctx.existing_files.is_empty() {
                    self.prune_missing_target_folder(
                        target_id,
                        &ctx,
                        cfg.unmonitor_deleted_media,
                        &profile,
                        &ruleset,
                        &mut report,
                    )
                    .await?;
                } else if opts.prune_missing && !ctx.existing_files.is_empty() && !can_prune {
                    tracing::warn!(
                        target_id = %target_id,
                        root_folder = %ctx.root_folder.path,
                        folder = %ctx.target.folder_path,
                        "skipping target pruning because root folder appears empty or unmounted"
                    );
                    warnings.push(format!(
                        "Root folder '{}' appears empty or unmounted; skipped pruning target {} ('{}')",
                        ctx.root_folder.path, target_id, ctx.target.label
                    ));
                }
                return Ok((report, warnings));
            }
            TargetFsStatus::Present => {}
        }

        let ffprobe_ok = if let Some(s) = session {
            s.ffprobe_ok
        } else if cfg.use_ffprobe {
            self.prober.is_available().await
        } else {
            false
        };

        let discovery =
            discover_video_files_in_dir(root_path, fs_res.target_dir, recycle_bin, &cancel)
                .await?;
        if !discovery.walk_errors.is_empty() {
            can_prune = false;
            let sample = discovery.walk_errors[0].as_str();
            tracing::warn!(
                target_id = %target_id,
                folder = %ctx.target.folder_path,
                walk_error_count = discovery.walk_errors.len(),
                first_error = %sample,
                "directory walk encountered I/O or permission errors; disabling pruning for this target scan"
            );
            warnings.push(format!(
                "Target {} ('{}') encountered {} directory walk error(s) (first: {sample}); pruning disabled for safety",
                target_id,
                ctx.target.label,
                discovery.walk_errors.len()
            ));
        }

        let mut existing_by_path: HashMap<String, usize> = ctx
            .existing_files
            .iter()
            .enumerate()
            .map(|(i, f)| (f.relative_path.clone(), i))
            .collect();

        let discovered: Vec<DiscoveredVideoFile> = if ctx.sibling_owned_paths.is_empty() {
            discovery.files
        } else {
            discovery
                .files
                .into_iter()
                .filter(|f| {
                    existing_by_path.contains_key(&f.relative_path)
                        || !ctx.sibling_owned_paths.contains(&f.relative_path)
                })
                .collect()
        };

        report.files_scanned = discovered.len();
        let (pending_upserts, seen_paths) = self
            .prepare_pending_scan_files(
                discovered,
                &ctx,
                &mut existing_by_path,
                cfg,
                opts,
                ffprobe_ok,
                profile.as_ref(),
                ruleset.as_ref(),
                &cancel,
                &mut report,
            )
            .await?;

        let (pruned_ids, pruned_ep_ids) =
            collect_pruned_files(&ctx, can_prune, &seen_paths, &mut report);

        if !pending_upserts.is_empty() || !pruned_ids.is_empty() {
            self.commit_target_scan_changes(
                target_id,
                &ctx.media_item,
                pending_upserts,
                pruned_ids,
                pruned_ep_ids,
                cfg.unmonitor_deleted_media,
                &profile,
                &ruleset,
            )
            .await?;
        }

        Ok((report, warnings))
    }

    async fn load_target_scan_context(
        &self,
        target_id: VersionTargetId,
    ) -> Result<TargetScanContext, CoreError> {
        let conn = self.db.read().conn();
        let target = version_targets::Entity::find_by_id(target_id.as_i64())
            .one(conn)
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Version target {} not found", target_id.as_i64()))
            })?;
        let root_folder = root_folders::Entity::find_by_id(target.root_folder_id)
            .one(conn)
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Root folder {} not found", target.root_folder_id))
            })?;
        let media_item = media_items::Entity::find_by_id(target.media_item_id)
            .one(conn)
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Media item {} not found", target.media_item_id))
            })?;
        let existing_files = media_files::Entity::find()
            .filter(media_files::Column::VersionTargetId.eq(target.id))
            .order_by_asc(media_files::Column::Id)
            .all(conn)
            .await?;

        let mut file_ep_map: HashMap<i64, Vec<EpisodeId>> = HashMap::new();
        if !existing_files.is_empty() {
            let fids: Vec<i64> = existing_files.iter().map(|f| f.id).collect();
            for chunk in fids.chunks(SCAN_DB_BATCH_CHUNK) {
                let joins = media_file_episodes::Entity::find()
                    .filter(media_file_episodes::Column::MediaFileId.is_in(chunk.to_vec()))
                    .all(conn)
                    .await?;
                for j in joins {
                    file_ep_map
                        .entry(j.media_file_id)
                        .or_default()
                        .push(EpisodeId::new(j.episode_id));
                }
            }
        }

        let item_episodes = if media_item.media_type != "movie" {
            episodes::Entity::find()
                .filter(episodes::Column::MediaItemId.eq(media_item.id))
                .order_by_asc(episodes::Column::SeasonNumber)
                .order_by_asc(episodes::Column::EpisodeNumber)
                .all(conn)
                .await?
        } else {
            Vec::new()
        };

        // Sibling-file ownership safeguard: when multiple version targets share the same
        // (root_folder_id, folder_path) under shared_folder layout, exclude relative_paths
        // already owned by sibling targets so scan_target never steals or double-counts them.
        let sibling_target_ids: Vec<i64> = version_targets::Entity::find()
            .select_only()
            .column(version_targets::Column::Id)
            .filter(version_targets::Column::RootFolderId.eq(target.root_folder_id))
            .filter(version_targets::Column::FolderPath.eq(&target.folder_path))
            .filter(version_targets::Column::Id.ne(target.id))
            .into_tuple()
            .all(conn)
            .await?;
        let mut sibling_owned_paths: HashSet<String> = HashSet::new();
        if !sibling_target_ids.is_empty() {
            for chunk in sibling_target_ids.chunks(SCAN_DB_BATCH_CHUNK) {
                let paths: Vec<String> = media_files::Entity::find()
                    .select_only()
                    .column(media_files::Column::RelativePath)
                    .filter(media_files::Column::VersionTargetId.is_in(chunk.to_vec()))
                    .into_tuple()
                    .all(conn)
                    .await?;
                sibling_owned_paths.extend(paths);
            }
        }

        Ok(TargetScanContext {
            target,
            root_folder,
            media_item,
            existing_files,
            file_ep_map,
            item_episodes,
            sibling_owned_paths,
        })
    }

    async fn prune_missing_target_folder(
        &self,
        target_id: VersionTargetId,
        ctx: &TargetScanContext,
        unmonitor_deleted: bool,
        profile: &Option<QualityProfile>,
        ruleset: &Arc<CompiledRuleset>,
        report: &mut TargetScanReport,
    ) -> Result<(), CoreError> {
        let pruned_ids: Vec<i64> = ctx.existing_files.iter().map(|e| e.id).collect();
        let mut unmonitor_ep_ids = BTreeSet::new();
        for existing in &ctx.existing_files {
            if let Some(ep_ids) = ctx.file_ep_map.get(&existing.id) {
                unmonitor_ep_ids.extend(ep_ids.iter().map(|e| e.as_i64()));
            }
        }
        report.files_pruned = pruned_ids.len();

        let now = Utc::now().fixed_offset();
        let media_item_type = ctx.media_item.media_type.clone();
        let profile_tx = profile.clone();
        let ruleset_tx = Arc::clone(ruleset);
        let hook_events = self
            .db
            .write_tx_retry(|tx| {
                let target_hooks = self.target_hooks.clone();
                let pruned_ids = pruned_ids.clone();
                let unmonitor_ep_ids = unmonitor_ep_ids.clone();
                let media_item_type = media_item_type.clone();
                let profile_tx = profile_tx.clone();
                let ruleset_tx = Arc::clone(&ruleset_tx);
                Box::pin(async move {
                    let Some(target_row) =
                        version_targets::Entity::find_by_id(target_id.as_i64())
                            .lock_exclusive_pg(tx)
                            .one(tx)
                            .await?
                    else {
                        return Ok::<_, CoreError>(Vec::new());
                    };

                    for chunk in pruned_ids.chunks(SCAN_DB_BATCH_CHUNK) {
                        media_files::Entity::delete_many()
                            .filter(media_files::Column::Id.is_in(chunk.to_vec()))
                            .exec(tx)
                            .await?;
                    }

                    if unmonitor_deleted {
                        if media_item_type == "movie" {
                            if target_row.monitored {
                                let mut active: version_targets::ActiveModel = target_row.into();
                                active.monitored = Set(false);
                                active.updated_at = Set(now);
                                active.update(tx).await?;
                            }
                        } else if !unmonitor_ep_ids.is_empty() {
                            let ep_vec: Vec<i64> = unmonitor_ep_ids.into_iter().collect();
                            for chunk in ep_vec.chunks(SCAN_DB_BATCH_CHUNK) {
                                version_target_episodes::Entity::update_many()
                                    .col_expr(
                                        version_target_episodes::Column::Monitored,
                                        Expr::value(false),
                                    )
                                    .filter(
                                        version_target_episodes::Column::VersionTargetId
                                            .eq(target_row.id),
                                    )
                                    .filter(
                                        version_target_episodes::Column::EpisodeId
                                            .is_in(chunk.to_vec()),
                                    )
                                    .exec(tx)
                                    .await?;
                            }
                        }
                    }

                    recompute_target_rollups(
                        tx,
                        target_id,
                        profile_tx.as_ref(),
                        Some(ruleset_tx.as_ref()),
                    )
                    .await?;
                    let mut hook_events = Vec::new();
                    for hook in &target_hooks {
                        hook_events.extend(hook.on_target_changed_tx(tx, target_id).await?);
                    }
                    Ok(hook_events)
                })
            })
            .await?;

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: MediaItemId::new(ctx.media_item.id),
            reason: "scan.target_pruned".to_string(),
        });
        for ev in hook_events {
            self.events.publish(ev);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn prepare_pending_scan_files(
        &self,
        discovered: Vec<DiscoveredVideoFile>,
        ctx: &TargetScanContext,
        existing_by_path: &mut HashMap<String, usize>,
        cfg: &MediaManagementConfig,
        opts: ScanOptions,
        ffprobe_ok: bool,
        profile: Option<&QualityProfile>,
        ruleset: &CompiledRuleset,
        cancel: &CancellationToken,
        report: &mut TargetScanReport,
    ) -> Result<(Vec<PendingScanFile>, HashSet<String>), CoreError> {
        let now_unix = Utc::now().timestamp();
        let is_multi_part_movie = ctx.media_item.media_type == "movie" && discovered.len() > 1;
        let mut seen_paths: HashSet<String> = HashSet::with_capacity(discovered.len());
        let valid_ep_set: HashSet<i64> = ctx.item_episodes.iter().map(|e| e.id).collect();
        let mut work_items: Vec<PreparedProbeItem> = Vec::new();

        for file in discovered {
            if cancel.is_cancelled() {
                return Err(CoreError::BadRequest("Scan cancelled".to_string()));
            }
            seen_paths.insert(file.relative_path.clone());

            let existing_idx = existing_by_path.remove(&file.relative_path);
            let existing_opt = existing_idx.map(|i| &ctx.existing_files[i]);
            let existing_ep_ids: Vec<EpisodeId> = existing_opt
                .and_then(|e| ctx.file_ep_map.get(&e.id))
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|eid| valid_ep_set.contains(&eid.as_i64()))
                .collect();

            let needs_probe = cfg.use_ffprobe
                && ffprobe_ok
                && existing_opt.is_some_and(|e| {
                    e.media_info_json.is_none()
                        || should_retry_probe_failed(e.media_info_json.as_deref(), now_unix)
                });
            let has_suspect_release_group = existing_opt.is_some_and(|e| {
                e.release_group.as_deref().is_some_and(|rg| {
                    is_suspect_release_group(
                        rg,
                        e.video_codec.as_deref(),
                        e.audio_codec.as_deref(),
                        e.resolution.as_deref(),
                    )
                })
            });
            let unchanged = existing_opt.is_some_and(|e| {
                e.size_bytes == file.size_bytes
                    && !opts.force_reprobe
                    && !needs_probe
                    && !has_suspect_release_group
                    && (ctx.media_item.media_type == "movie" || !existing_ep_ids.is_empty())
            });
            if unchanged {
                report.files_unchanged += 1;
                continue;
            }

            let source_name = existing_opt
                .and_then(|e| e.original_filename.as_deref())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&file.file_name)
                .to_string();

            let matched_episode_ids: Vec<i64> = if ctx.media_item.media_type != "movie" {
                if !existing_ep_ids.is_empty() {
                    existing_ep_ids.iter().map(|e| e.as_i64()).collect()
                } else {
                    let parsed_for_matching = parse_release_name(&source_name);
                    let mut ep_ids = match_episodes_for_file(
                        &ctx.media_item.media_type,
                        &parsed_for_matching,
                        &file.file_name,
                        file.parent_dir_name.as_deref(),
                        &ctx.item_episodes,
                    );
                    if ep_ids.is_empty() && source_name != file.file_name {
                        let fallback_parsed = parse_release_name(&file.file_name);
                        ep_ids = match_episodes_for_file(
                            &ctx.media_item.media_type,
                            &fallback_parsed,
                            &file.file_name,
                            file.parent_dir_name.as_deref(),
                            &ctx.item_episodes,
                        );
                    }
                    if ep_ids.is_empty() {
                        report.unmapped_video_files.push(file.relative_path);
                        continue;
                    }
                    ep_ids.into_iter().map(|e| e.as_i64()).collect()
                }
            } else {
                Vec::new()
            };

            work_items.push(PreparedProbeItem {
                file,
                existing_idx,
                source_name,
                matched_episode_ids,
            });
        }

        // Run ffprobe concurrently across changed/new files (still bounded by MediaInfoProber's
        // shared semaphore) using owned `'static` `(slot, abs_path)` inputs so the future stays `Send`.
        let mut probed_by_slot: Vec<Option<ProbedMediaInfo>> = vec![None; work_items.len()];
        if cfg.use_ffprobe && ffprobe_ok && !work_items.is_empty() {
            let probe_inputs: Vec<(usize, PathBuf)> = work_items
                .iter()
                .enumerate()
                .map(|(slot, item)| (slot, item.file.abs_path.clone()))
                .collect();
            let prober = self.prober.clone();
            let probed_results = stream::iter(probe_inputs)
                .map(|(slot, abs_path)| {
                    let prober = prober.clone();
                    let cancel = cancel.clone();
                    async move {
                        if cancel.is_cancelled() {
                            return Err(CoreError::BadRequest("Scan cancelled".to_string()));
                        }
                        let probed = prober.probe_file(&abs_path).await;
                        Ok::<_, CoreError>((slot, probed))
                    }
                })
                .buffer_unordered(MAX_CONCURRENT_TARGET_PROBES)
                .collect::<Vec<_>>()
                .await;
            for res in probed_results {
                let (slot, probed) = res?;
                probed_by_slot[slot] = probed;
            }
        }

        let mut pending_upserts = Vec::with_capacity(work_items.len());
        for (item, probed) in work_items.into_iter().zip(probed_by_slot) {
            if probed.is_some() {
                report.files_probed += 1;
            }
            let existing_opt = item.existing_idx.map(|i| &ctx.existing_files[i]);
            let existing_real_json = existing_opt
                .and_then(|e| e.media_info_json.clone())
                .filter(|s| !is_probe_failed_sentinel(Some(s)));
            let preserved_probed = if probed.is_none() {
                existing_real_json
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<ProbedMediaInfo>(s).ok())
            } else {
                None
            };

            let meta = extract_file_metadata(
                &item.file.relative_path,
                Some(&item.source_name),
                item.file.size_bytes,
                ctx.media_item.runtime_mins,
                ctx.media_item.original_language.as_deref(),
                probed.as_ref().or(preserved_probed.as_ref()),
                profile,
                Some(ruleset),
            );

            let final_media_info_json = if probed.is_some() {
                meta.media_info_json.clone()
            } else if let Some(prev) = existing_real_json {
                Some(prev)
            } else if cfg.use_ffprobe && ffprobe_ok {
                Some(make_probe_failed_sentinel(now_unix))
            } else {
                existing_opt.and_then(|e| e.media_info_json.clone())
            };

            let part_number = existing_opt
                .and_then(|e| e.part_number)
                .or_else(|| {
                    is_multi_part_movie
                        .then(|| extract_movie_part_number(&item.file.file_name).map(|n| n as i32))
                        .flatten()
                });

            if existing_opt.is_some() {
                report.files_updated += 1;
            } else {
                report.files_added += 1;
            }

            pending_upserts.push(PendingScanFile {
                relative_path: item.file.relative_path,
                size_bytes: item.file.size_bytes,
                part_number,
                meta,
                source_name: item.source_name,
                media_info_json: final_media_info_json,
                episode_ids: item.matched_episode_ids,
                target_edition: ctx.target.edition.clone(),
            });
        }

        Ok((pending_upserts, seen_paths))
    }

    #[allow(clippy::too_many_arguments)]
    async fn commit_target_scan_changes(
        &self,
        target_id: VersionTargetId,
        media_item: &media_items::Model,
        pending_upserts: Vec<PendingScanFile>,
        pruned_ids: Vec<i64>,
        pruned_ep_ids: BTreeSet<i64>,
        unmonitor_deleted: bool,
        profile: &Option<QualityProfile>,
        ruleset: &Arc<CompiledRuleset>,
    ) -> Result<(), CoreError> {
        let now = Utc::now().fixed_offset();
        let media_item_type = media_item.media_type.clone();
        let profile_tx = profile.clone();
        let ruleset_tx = Arc::clone(ruleset);

        let hook_events = self
            .db
            .write_tx_retry(|tx| {
                let target_hooks = self.target_hooks.clone();
                let pending_upserts = pending_upserts.clone();
                let pruned_ids = pruned_ids.clone();
                let pruned_ep_ids = pruned_ep_ids.clone();
                let media_item_type = media_item_type.clone();
                let profile_tx = profile_tx.clone();
                let ruleset_tx = Arc::clone(&ruleset_tx);
                Box::pin(async move {
                    let Some(target_row) =
                        version_targets::Entity::find_by_id(target_id.as_i64())
                            .lock_exclusive_pg(tx)
                            .one(tx)
                            .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Version target {} not found",
                            target_id.as_i64()
                        )));
                    };

                    if !pending_upserts.is_empty() {
                        upsert_target_media_files_in_tx(tx, target_row.id, pending_upserts, now)
                            .await?;
                    }

                    if !pruned_ids.is_empty() {
                        prune_target_media_files_in_tx(
                            tx,
                            &target_row,
                            &media_item_type,
                            pruned_ids,
                            pruned_ep_ids,
                            unmonitor_deleted,
                            now,
                        )
                        .await?;
                    }

                    recompute_target_rollups(
                        tx,
                        target_id,
                        profile_tx.as_ref(),
                        Some(ruleset_tx.as_ref()),
                    )
                    .await?;
                    let mut hook_events = Vec::new();
                    for hook in &target_hooks {
                        hook_events.extend(hook.on_target_changed_tx(tx, target_id).await?);
                    }
                    Ok::<_, CoreError>(hook_events)
                })
            })
            .await?;

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: MediaItemId::new(media_item.id),
            reason: "scan.target_updated".to_string(),
        });
        for ev in hook_events {
            self.events.publish(ev);
        }
        Ok(())
    }
}
