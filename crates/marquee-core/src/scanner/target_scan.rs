//! Single-target filesystem scan, `ffprobe` metadata extraction, and DB reconciliation.
//!
//! Owns per-target lock acquisition, NAS/empty-root/walk-error pruning guards, sibling-target
//! shared-folder isolation, file upsert/prune commits, rollup recomputation, and request
//! reconciliation (`reconcile_requests_for_target_tx` + `DomainEvent::RequestUpdated`).
//! Does *not* own library-wide folder discovery (`library_scan`) or media-item deletion.
//! Invariants: filesystem walks and `ffprobe` run strictly outside DB write transactions;
//! request reconciliation advances open requests forward and never regresses already-`available`
//! requests when files are pruned.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use marquee_db::entities::{
    episodes, media_file_episodes, media_files, media_items, root_folders,
    version_target_episodes, version_targets,
};
use marquee_db::rollups::recompute_target_rollups;
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::parser::parse_release_name;
use marquee_domain::quality::{CompiledRuleset, QualityProfile};
use marquee_domain::{EpisodeId, MediaItemId, QualityProfileId, VersionTargetId};
use marquee_integrations::mediainfo::ProbedMediaInfo;
use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set,
};
use tokio_util::sync::CancellationToken;

use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::media_fs::{
    ExtractedFileMetadata, extract_file_metadata, is_within_recycle_bin,
    load_media_management_config, resolve_target_dir,
};
use super::{
    PROBE_FAILED_SENTINEL, SCAN_DB_BATCH_CHUNK, ScannerService, is_probe_failed_sentinel,
};
use super::discovery::{
    clean_opt_len_str, discover_video_files_in_dir, match_episodes_for_file,
};
use super::types::{DiscoveredVideoFile, ScanOptions, TargetScanReport};

struct TargetScanContext {
    target: version_targets::Model,
    root_folder: root_folders::Model,
    media_item: media_items::Model,
    existing_files: Vec<media_files::Model>,
    file_ep_map: HashMap<i64, Vec<EpisodeId>>,
    item_episodes: Vec<episodes::Model>,
    sibling_owned_paths: HashSet<String>,
}

struct PendingScanFile {
    relative_path: String,
    size_bytes: i64,
    part_number: Option<i32>,
    meta: ExtractedFileMetadata,
    source_name: String,
    media_info_json: Option<String>,
    episode_ids: Vec<i64>,
    target_edition: Option<String>,
}

impl ScannerService {
    pub async fn scan_target(
        &self,
        target_id: VersionTargetId,
        opts: ScanOptions,
        cancel: CancellationToken,
    ) -> Result<TargetScanReport, CoreError> {
        let (report, _warnings) = self.scan_target_inner(target_id, opts, cancel).await?;
        Ok(report)
    }

    pub(super) async fn scan_target_inner(
        &self,
        target_id: VersionTargetId,
        opts: ScanOptions,
        cancel: CancellationToken,
    ) -> Result<(TargetScanReport, Vec<String>), CoreError> {
        let _target_lock = self.target_locks.lock_target(target_id).await;

        let ctx = self.load_target_scan_context(target_id).await?;
        let cfg = load_media_management_config(&self.config_store).await?;
        let profile = match ctx.target.quality_profile_id {
            Some(pid) => Some(
                self.quality
                    .get_domain_profile(QualityProfileId::new(pid))
                    .await?,
            ),
            None => None,
        };
        let ruleset = self.quality.compiled_ruleset().await?;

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
        let fs_res = resolve_target_scan_fs(
            root_path.clone(),
            ctx.target.folder_path.clone(),
            recycle_bin.clone(),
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

        let ffprobe_ok = if cfg.use_ffprobe {
            self.prober.is_available().await
        } else {
            false
        };

        let discovery =
            discover_video_files_in_dir(root_path, fs_res.target_dir, recycle_bin).await?;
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

        let mut existing_by_path: HashMap<String, &media_files::Model> = ctx
            .existing_files
            .iter()
            .map(|f| (f.relative_path.clone(), f))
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
                &cfg,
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

        let changed_requests = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let Some(target_row) =
                        version_targets::Entity::find_by_id(target_id.as_i64())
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
                    let changed_requests =
                        crate::requests::reconcile::reconcile_requests_for_target_tx(tx, target_id)
                            .await?;
                    Ok(changed_requests)
                })
            })
            .await?;

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: MediaItemId::new(ctx.media_item.id),
            reason: "scan.target_pruned".to_string(),
        });
        for (request_id, user_id, status) in changed_requests {
            self.events.publish(DomainEvent::RequestUpdated {
                request_id,
                user_id,
                status,
            });
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn prepare_pending_scan_files(
        &self,
        discovered: Vec<DiscoveredVideoFile>,
        ctx: &TargetScanContext,
        existing_by_path: &mut HashMap<String, &media_files::Model>,
        cfg: &MediaManagementConfig,
        opts: ScanOptions,
        ffprobe_ok: bool,
        profile: Option<&QualityProfile>,
        ruleset: &CompiledRuleset,
        cancel: &CancellationToken,
        report: &mut TargetScanReport,
    ) -> Result<(Vec<PendingScanFile>, HashSet<String>), CoreError> {
        let mut seen_paths: HashSet<String> = HashSet::with_capacity(discovered.len());
        let valid_ep_set: HashSet<i64> = ctx.item_episodes.iter().map(|e| e.id).collect();
        let mut pending_upserts: Vec<PendingScanFile> = Vec::new();

        for file in discovered {
            if cancel.is_cancelled() {
                return Err(CoreError::BadRequest("Scan cancelled".to_string()));
            }
            seen_paths.insert(file.relative_path.clone());

            let existing_opt = existing_by_path.remove(&file.relative_path);
            let existing_ep_ids: Vec<EpisodeId> = existing_opt
                .and_then(|e| ctx.file_ep_map.get(&e.id))
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|eid| valid_ep_set.contains(&eid.as_i64()))
                .collect();

            let unchanged = existing_opt.is_some_and(|e| {
                e.size_bytes == file.size_bytes
                    && !opts.force_reprobe
                    && (!cfg.use_ffprobe || !ffprobe_ok || e.media_info_json.is_some())
                    && (ctx.media_item.media_type == "movie" || !existing_ep_ids.is_empty())
            });
            if unchanged {
                report.files_unchanged += 1;
                continue;
            }

            let source_name = existing_opt
                .and_then(|e| e.original_filename.as_deref())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&file.file_name);

            let matched_episode_ids: Vec<i64> = if ctx.media_item.media_type != "movie" {
                if !existing_ep_ids.is_empty() {
                    existing_ep_ids.iter().map(|e| e.as_i64()).collect()
                } else {
                    let parsed_for_matching = parse_release_name(source_name);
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

            let probed = if cfg.use_ffprobe && ffprobe_ok {
                let p = self.prober.probe_file(&file.abs_path).await;
                if p.is_some() {
                    report.files_probed += 1;
                }
                p
            } else {
                None
            };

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
                &file.relative_path,
                Some(source_name),
                file.size_bytes,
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
                Some(PROBE_FAILED_SENTINEL.to_string())
            } else {
                existing_opt.and_then(|e| e.media_info_json.clone())
            };

            if existing_opt.is_some() {
                report.files_updated += 1;
            } else {
                report.files_added += 1;
            }

            pending_upserts.push(PendingScanFile {
                relative_path: file.relative_path,
                size_bytes: file.size_bytes,
                part_number: existing_opt.and_then(|e| e.part_number),
                meta,
                source_name: source_name.to_string(),
                media_info_json: final_media_info_json,
                episode_ids: matched_episode_ids,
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

        let changed_requests = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let Some(target_row) =
                        version_targets::Entity::find_by_id(target_id.as_i64())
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
                    let changed_requests =
                        crate::requests::reconcile::reconcile_requests_for_target_tx(tx, target_id)
                            .await?;
                    Ok::<_, CoreError>(changed_requests)
                })
            })
            .await?;

        self.events.publish(DomainEvent::MediaUpdated {
            media_item_id: MediaItemId::new(media_item.id),
            reason: "scan.target_updated".to_string(),
        });
        for (request_id, user_id, status) in changed_requests {
            self.events.publish(DomainEvent::RequestUpdated {
                request_id,
                user_id,
                status,
            });
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
enum TargetFsStatus {
    Present,
    NotFound,
    Inaccessible(String),
}

struct TargetScanFsResolution {
    target_dir: PathBuf,
    root_is_empty: bool,
    target_status: TargetFsStatus,
}

fn is_root_sentinel_entry(
    entry_name: &str,
    entry_path: &Path,
    root_path: &Path,
    recycle_bin: Option<&Path>,
) -> bool {
    let lower = entry_name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "lost+found"
            | ".keep"
            | ".gitkeep"
            | "@eadir"
            | "#recycle"
            | "@recycle"
            | ".ds_store"
            | "thumbs.db"
    ) {
        return true;
    }
    if let Some(bin) = recycle_bin {
        if is_within_recycle_bin(entry_path, Some(bin)) {
            return true;
        }
        if let (Some(bin_parent), Some(bin_name)) = (bin.parent(), bin.file_name()) {
            let same_parent = bin_parent == root_path
                || matches!(
                    (
                        std::fs::canonicalize(bin_parent),
                        std::fs::canonicalize(root_path),
                    ),
                    (Ok(bp), Ok(rp)) if bp == rp
                );
            if same_parent && entry_path.file_name() == Some(bin_name) {
                return true;
            }
        }
    }
    false
}

fn root_has_only_sentinel_or_no_entries(root_path: &Path, recycle_bin: Option<&Path>) -> bool {
    let Ok(rd) = std::fs::read_dir(root_path) else {
        return true;
    };
    for entry_res in rd {
        let Ok(entry) = entry_res else {
            // Read error while enumerating root -> treat as degraded/empty to prevent pruning.
            return true;
        };
        let entry_path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !is_root_sentinel_entry(&name_str, &entry_path, root_path, recycle_bin) {
            return false;
        }
    }
    true
}

async fn resolve_target_scan_fs(
    root_path: PathBuf,
    target_folder_rel: String,
    recycle_bin: Option<PathBuf>,
) -> Result<TargetScanFsResolution, CoreError> {
    tokio::task::spawn_blocking(move || {
        let root_meta = match std::fs::metadata(&root_path) {
            Ok(m) if m.is_dir() => m,
            Ok(_) => {
                return Ok(TargetScanFsResolution {
                    target_dir: root_path.join(&target_folder_rel),
                    root_is_empty: true,
                    target_status: TargetFsStatus::Inaccessible(format!(
                        "root folder '{}' is not a directory",
                        root_path.display()
                    )),
                });
            }
            Err(e) => {
                return Ok(TargetScanFsResolution {
                    target_dir: root_path.join(&target_folder_rel),
                    root_is_empty: true,
                    target_status: TargetFsStatus::Inaccessible(format!(
                        "root folder '{}': {e}",
                        root_path.display()
                    )),
                });
            }
        };
        let _ = root_meta;

        let root_is_empty =
            root_has_only_sentinel_or_no_entries(&root_path, recycle_bin.as_deref());

        let target_dir = match resolve_target_dir(&root_path, &target_folder_rel) {
            Ok(dir) => dir,
            Err(err) => {
                let msg = err.to_string();
                if msg.contains("cannot be inspected:") || msg.contains("is not accessible:") {
                    return Ok(TargetScanFsResolution {
                        target_dir: root_path.join(&target_folder_rel),
                        root_is_empty,
                        target_status: TargetFsStatus::Inaccessible(msg),
                    });
                }
                return Err(err);
            }
        };

        let target_status = match std::fs::metadata(&target_dir) {
            Ok(_) => TargetFsStatus::Present,
            Err(e) if e.kind() == ErrorKind::NotFound => TargetFsStatus::NotFound,
            Err(e) => TargetFsStatus::Inaccessible(format!(
                "target path '{}': {e}",
                target_dir.display()
            )),
        };

        Ok::<_, CoreError>(TargetScanFsResolution {
            target_dir,
            root_is_empty,
            target_status,
        })
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("Scan dir resolution panicked: {e}")))?
}

fn collect_pruned_files(
    ctx: &TargetScanContext,
    can_prune: bool,
    seen_paths: &HashSet<String>,
    report: &mut TargetScanReport,
) -> (Vec<i64>, BTreeSet<i64>) {
    let mut pruned_ids = Vec::new();
    let mut pruned_ep_ids = BTreeSet::new();
    if !can_prune {
        return (pruned_ids, pruned_ep_ids);
    }
    for existing in &ctx.existing_files {
        if !seen_paths.contains(&existing.relative_path) {
            if let Some(ep_ids) = ctx.file_ep_map.get(&existing.id) {
                pruned_ep_ids.extend(ep_ids.iter().map(|e| e.as_i64()));
            }
            pruned_ids.push(existing.id);
            report.files_pruned += 1;
        }
    }
    (pruned_ids, pruned_ep_ids)
}

async fn upsert_target_media_files_in_tx(
    tx: &sea_orm::DatabaseTransaction,
    target_row_id: i64,
    pending_upserts: Vec<PendingScanFile>,
    now: chrono::DateTime<chrono::FixedOffset>,
) -> Result<(), CoreError> {
    let ep_by_rel: HashMap<String, Vec<i64>> = pending_upserts
        .iter()
        .map(|p| (p.relative_path.clone(), p.episode_ids.clone()))
        .collect();
    let models: Vec<media_files::ActiveModel> = pending_upserts
        .into_iter()
        .map(|p| media_files::ActiveModel {
            version_target_id: Set(target_row_id),
            relative_path: Set(p.relative_path),
            size_bytes: Set(p.size_bytes),
            part_number: Set(p.part_number),
            resolution: Set(clean_opt_len_str(p.meta.resolution, 32)),
            video_codec: Set(clean_opt_len_str(p.meta.video_codec, 32)),
            hdr_format: Set(clean_opt_len_str(p.meta.hdr_format, 32)),
            audio_codec: Set(clean_opt_len_str(p.meta.audio_codec, 32)),
            audio_channels: Set(clean_opt_len_str(p.meta.audio_channels, 16)),
            audio_languages: Set(clean_opt_len_str(p.meta.audio_languages_csv, 255)),
            subtitle_languages: Set(clean_opt_len_str(p.meta.subtitle_languages_csv, 255)),
            release_group: Set(clean_opt_len_str(p.meta.release_group, 64)),
            quality_source: Set(clean_opt_len_str(p.meta.quality_source, 32)),
            quality_tier: Set(clean_opt_len_str(p.meta.quality_tier, 64)),
            custom_format_score: Set(p.meta.custom_format_score),
            edition: Set(clean_opt_len_str(p.meta.edition.or(p.target_edition), 128)),
            original_filename: Set(clean_opt_len_str(Some(p.source_name), 512)),
            media_info_json: Set(p.media_info_json),
            discovered_at: Set(now),
            ..Default::default()
        })
        .collect();

    for chunk in models.chunks(SCAN_DB_BATCH_CHUNK) {
        match media_files::Entity::insert_many(chunk.to_vec())
            .on_conflict(
                OnConflict::columns([
                    media_files::Column::VersionTargetId,
                    media_files::Column::RelativePath,
                ])
                .update_columns([
                    media_files::Column::SizeBytes,
                    media_files::Column::PartNumber,
                    media_files::Column::Resolution,
                    media_files::Column::VideoCodec,
                    media_files::Column::HdrFormat,
                    media_files::Column::AudioCodec,
                    media_files::Column::AudioChannels,
                    media_files::Column::AudioLanguages,
                    media_files::Column::SubtitleLanguages,
                    media_files::Column::ReleaseGroup,
                    media_files::Column::QualitySource,
                    media_files::Column::QualityTier,
                    media_files::Column::CustomFormatScore,
                    media_files::Column::Edition,
                    media_files::Column::OriginalFilename,
                    media_files::Column::MediaInfoJson,
                ])
                .to_owned(),
            )
            .exec(tx)
            .await
        {
            Ok(_) | Err(sea_orm::DbErr::RecordNotInserted) => {}
            Err(e) => return Err(e.into()),
        }
    }

    let all_target_files = media_files::Entity::find()
        .filter(media_files::Column::VersionTargetId.eq(target_row_id))
        .all(tx)
        .await?;
    let touched_ids: Vec<i64> = all_target_files
        .iter()
        .filter(|f| ep_by_rel.contains_key(&f.relative_path))
        .map(|f| f.id)
        .collect();
    for chunk in touched_ids.chunks(SCAN_DB_BATCH_CHUNK) {
        media_file_episodes::Entity::delete_many()
            .filter(media_file_episodes::Column::MediaFileId.is_in(chunk.to_vec()))
            .exec(tx)
            .await?;
    }
    let mut join_models: Vec<media_file_episodes::ActiveModel> = Vec::new();
    for f in &all_target_files {
        if let Some(ep_ids) = ep_by_rel.get(&f.relative_path) {
            for &eid in ep_ids {
                join_models.push(media_file_episodes::ActiveModel {
                    media_file_id: Set(f.id),
                    episode_id: Set(eid),
                });
            }
        }
    }
    for chunk in join_models.chunks(SCAN_DB_BATCH_CHUNK) {
        media_file_episodes::Entity::insert_many(chunk.to_vec())
            .exec(tx)
            .await?;
    }
    Ok(())
}

async fn prune_target_media_files_in_tx(
    tx: &sea_orm::DatabaseTransaction,
    target_row: &version_targets::Model,
    media_item_type: &str,
    pruned_ids: Vec<i64>,
    pruned_ep_ids: BTreeSet<i64>,
    unmonitor_deleted: bool,
    now: chrono::DateTime<chrono::FixedOffset>,
) -> Result<(), CoreError> {
    for chunk in pruned_ids.chunks(SCAN_DB_BATCH_CHUNK) {
        media_files::Entity::delete_many()
            .filter(media_files::Column::Id.is_in(chunk.to_vec()))
            .exec(tx)
            .await?;
    }
    if !unmonitor_deleted {
        return Ok(());
    }

    let remaining_files = media_files::Entity::find()
        .filter(media_files::Column::VersionTargetId.eq(target_row.id))
        .all(tx)
        .await?;
    if media_item_type == "movie" {
        if remaining_files.is_empty() && target_row.monitored {
            let mut active: version_targets::ActiveModel = target_row.clone().into();
            active.monitored = Set(false);
            active.updated_at = Set(now);
            active.update(tx).await?;
        }
        return Ok(());
    }

    if pruned_ep_ids.is_empty() {
        return Ok(());
    }

    let remaining_ids: Vec<i64> = remaining_files.iter().map(|f| f.id).collect();
    let still_covered: HashSet<i64> = if remaining_ids.is_empty() {
        HashSet::new()
    } else {
        let mut covered = HashSet::new();
        for chunk in remaining_ids.chunks(SCAN_DB_BATCH_CHUNK) {
            let rows = media_file_episodes::Entity::find()
                .filter(media_file_episodes::Column::MediaFileId.is_in(chunk.to_vec()))
                .all(tx)
                .await?;
            covered.extend(rows.into_iter().map(|j| j.episode_id));
        }
        covered
    };
    let to_unmonitor: Vec<i64> = pruned_ep_ids
        .into_iter()
        .filter(|eid| !still_covered.contains(eid))
        .collect();
    for chunk in to_unmonitor.chunks(SCAN_DB_BATCH_CHUNK) {
        version_target_episodes::Entity::update_many()
            .col_expr(
                version_target_episodes::Column::Monitored,
                Expr::value(false),
            )
            .filter(version_target_episodes::Column::VersionTargetId.eq(target_row.id))
            .filter(version_target_episodes::Column::EpisodeId.is_in(chunk.to_vec()))
            .exec(tx)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn resolve_target_scan_fs_ignores_mountpoint_sentinels_and_recycle_bin() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("nas-movies");
        std::fs::create_dir_all(&root).unwrap();

        // Populate mountpoint with only OS/NAS sentinel entries and an in-root recycle bin.
        std::fs::create_dir_all(root.join("lost+found")).unwrap();
        std::fs::create_dir_all(root.join("@eaDir")).unwrap();
        std::fs::create_dir_all(root.join("#recycle")).unwrap();
        std::fs::create_dir_all(root.join("@Recycle")).unwrap();
        std::fs::create_dir_all(root.join(".marquee-trash")).unwrap();
        std::fs::write(root.join(".keep"), b"").unwrap();
        std::fs::write(root.join(".gitkeep"), b"").unwrap();
        std::fs::write(root.join(".DS_Store"), b"").unwrap();
        std::fs::write(root.join("Thumbs.db"), b"").unwrap();

        let res = resolve_target_scan_fs(
            root.clone(),
            "Inception (2010)".to_string(),
            Some(root.join(".marquee-trash")),
        )
        .await
        .expect("resolved");
        assert!(
            res.root_is_empty,
            "mountpoint containing only sentinel entries and recycle bin must be treated as empty"
        );
        assert_eq!(res.target_status, TargetFsStatus::NotFound);

        // Adding one real media directory marks root non-empty.
        std::fs::create_dir_all(root.join("Interstellar (2014)")).unwrap();
        let res2 = resolve_target_scan_fs(
            root.clone(),
            "Inception (2010)".to_string(),
            Some(root.join(".marquee-trash")),
        )
        .await
        .expect("resolved");
        assert!(!res2.root_is_empty);
        assert_eq!(res2.target_status, TargetFsStatus::NotFound);
    }

    #[tokio::test]
    async fn resolve_target_scan_fs_classifies_non_notfound_os_error_as_inaccessible() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("nas-movies");
        std::fs::create_dir_all(&root).unwrap();
        // Create a regular file where an intermediate path component is expected -> ENOTDIR (not NotFound).
        std::fs::write(root.join("Collection"), b"not-a-dir").unwrap();

        let res = resolve_target_scan_fs(
            root,
            "Collection/Inception (2010)".to_string(),
            None,
        )
        .await
        .expect("resolved");
        assert!(
            matches!(res.target_status, TargetFsStatus::Inaccessible(_)),
            "non-NotFound OS error must be classified as Inaccessible, got {:?}",
            res.target_status
        );
    }
}
