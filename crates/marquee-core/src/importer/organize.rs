//! Single-target and bulk file rename/organize preview and apply engine.
//!
//! Owns `preview_organize`, `apply_organize`, `preview_organize_bulk`, and `apply_organize_bulk`
//! on `ImportService`, staging atomic two-phase renames and emitting debounced media-server refreshes.
//! Does *not* own naming templates (`importer::naming`) or job scheduling (`importer::jobs`).
//! Invariants: holds per-target locks during apply and executes filesystem moves outside DB write TXs.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::Utc;
use marquee_db::entities::{
    activity_history, episodes, media_files, media_items, version_targets,
};
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::quality::{CompiledRuleset, QualityProfile};
use marquee_domain::{
    ActivityEventType, LibraryId, MediaFileId, MediaItemId, QualityProfileId, VersionTargetId,
};
use marquee_integrations::mediainfo::ProbedMediaInfo;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use serde_json::json;
use uuid::Uuid;

use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::jobs::JobContext;
use crate::media_fs::{
    OUTBOX_TOPIC_MEDIA_SERVER_REFRESH, OUTBOX_TOPIC_NOTIFICATION_DISPATCH, TransferMode,
    atomic_transfer_file, atomic_transfer_file_with_group_fallback, ensure_within_root,
    extract_file_metadata, hash_dedup_key,
    load_media_management_config, normalize_rel_path, prune_empty_dirs_up_to,
    resolve_target_base_dir,
};
use crate::outbox::{MEDIA_SERVER_REFRESH_DEBOUNCE_SECS, OutboxDispatcher, OutboxEventInput};

use super::naming::{build_naming_context, render_relative_path};
use super::{
    BulkOrganizeApplyReport, BulkOrganizeApplyRequest, BulkOrganizePreviewQuery,
    BulkOrganizePreviewResponse, BulkOrganizeTargetFailure, BulkOrganizeTargetPreview,
    ImportService, OrganizeApplyReport, OrganizePreviewItem, TargetImportContext,
};

const BULK_PREVIEW_CHUNK_SIZE: usize = 200;
const BULK_APPLY_CHUNK_SIZE: usize = 100;
const MAX_STORED_BULK_FAILURES: usize = 200;

#[derive(Clone)]
struct PlannedOrganizeMove {
    media_file_id: i64,
    old_rel: String,
    new_rel: String,
    src_abs: PathBuf,
    tmp_abs: PathBuf,
    dest_abs: PathBuf,
    dest_parent_str: String,
}

fn compute_organize_preview_items(
    cfg: &MediaManagementConfig,
    ctx: &TargetImportContext,
    profile: Option<&QualityProfile>,
    ruleset: &CompiledRuleset,
) -> Vec<OrganizePreviewItem> {
    let ep_map: HashMap<i64, &episodes::Model> =
        ctx.item_episodes.iter().map(|e| (e.id, e)).collect();

    let mut used_proposals: HashSet<String> = HashSet::new();
    let mut items = Vec::with_capacity(ctx.existing_files.len());

    for file in &ctx.existing_files {
        let mut matched_eps: Vec<episodes::Model> = ctx
            .file_ep_map
            .get(&file.id)
            .into_iter()
            .flatten()
            .filter_map(|eid| ep_map.get(eid).copied().cloned())
            .collect();
        matched_eps.sort_by_key(|e| (e.season_number, e.episode_number, e.id));

        if ctx.media_item.media_type != "movie" && matched_eps.is_empty() {
            used_proposals.insert(file.relative_path.clone());
            items.push(OrganizePreviewItem {
                media_file_id: MediaFileId::new(file.id),
                current_relative_path: file.relative_path.clone(),
                proposed_relative_path: file.relative_path.clone(),
                changed: false,
            });
            continue;
        }

        let probed: Option<ProbedMediaInfo> = file
            .media_info_json
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok());
        let fallback_name = file
            .original_filename
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&file.relative_path);

        let meta = extract_file_metadata(
            &file.relative_path,
            Some(fallback_name),
            file.size_bytes,
            ctx.media_item.runtime_mins,
            ctx.media_item.original_language.as_deref(),
            probed.as_ref(),
            profile,
            Some(ruleset),
        );

        let naming_ctx = build_naming_context(
            ctx,
            &matched_eps,
            &meta,
            file.original_filename
                .as_deref()
                .or(Some(&file.relative_path)),
        );
        let ext = Path::new(&file.relative_path)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("mkv");

        let base_rel = render_relative_path(cfg, ctx, &matched_eps, &naming_ctx, ext);
        let proposed = ensure_unique_relative_in_set(&base_rel, &mut used_proposals);
        let changed = proposed != file.relative_path;

        items.push(OrganizePreviewItem {
            media_file_id: MediaFileId::new(file.id),
            current_relative_path: file.relative_path.clone(),
            proposed_relative_path: proposed,
            changed,
        });
    }

    items
}

impl ImportService {
    pub async fn preview_organize(
        &self,
        target_id: VersionTargetId,
    ) -> Result<Vec<OrganizePreviewItem>, CoreError> {
        let mut cfg = load_media_management_config(&self.config_store).await?;
        // Organize explicitly previews template formatting even if auto-rename on import is disabled.
        cfg.rename_movies = true;
        cfg.rename_episodes = true;

        let ctx = self.load_target_context(target_id).await?;
        let profile = match ctx.target.quality_profile_id {
            Some(pid) => Some(
                self.quality
                    .get_domain_profile(QualityProfileId::new(pid))
                    .await?,
            ),
            None => None,
        };
        let ruleset = self.quality.compiled_ruleset().await?;

        Ok(compute_organize_preview_items(
            &cfg,
            &ctx,
            profile.as_ref(),
            ruleset.as_ref(),
        ))
    }

    async fn resolve_bulk_organize_target_ids(
        &self,
        library_id: Option<LibraryId>,
        target_ids: Option<&[VersionTargetId]>,
        exclude_target_ids: &[VersionTargetId],
        search: Option<&str>,
    ) -> Result<Vec<i64>, CoreError> {
        let conn = self.db.read().conn();
        let exclude_set: HashSet<i64> = exclude_target_ids.iter().map(|id| id.as_i64()).collect();

        let mut targets: Vec<version_targets::Model> = if let Some(ids) = target_ids {
            let mut deduped: Vec<i64> = ids
                .iter()
                .map(|id| id.as_i64())
                .filter(|id| !exclude_set.contains(id))
                .collect();
            deduped.sort_unstable();
            deduped.dedup();

            let mut loaded = Vec::with_capacity(deduped.len());
            for chunk in deduped.chunks(250) {
                let mut q = version_targets::Entity::find()
                    .filter(version_targets::Column::Id.is_in(chunk.to_vec()))
                    .filter(version_targets::Column::FileCount.gt(0));
                if let Some(lid) = library_id {
                    q = q.filter(version_targets::Column::LibraryId.eq(lid.as_i64()));
                }
                loaded.extend(q.all(conn).await?);
            }
            loaded
        } else {
            let mut q = version_targets::Entity::find()
                .filter(version_targets::Column::FileCount.gt(0));
            if let Some(lid) = library_id {
                q = q.filter(version_targets::Column::LibraryId.eq(lid.as_i64()));
            }
            q.all(conn)
                .await?
                .into_iter()
                .filter(|t| !exclude_set.contains(&t.id))
                .collect()
        };

        if targets.is_empty() {
            return Ok(Vec::new());
        }

        let mut media_ids: Vec<i64> = targets.iter().map(|t| t.media_item_id).collect();
        media_ids.sort_unstable();
        media_ids.dedup();

        let mut media_meta: HashMap<i64, (String, String)> = HashMap::with_capacity(media_ids.len());
        for chunk in media_ids.chunks(250) {
            for m in media_items::Entity::find()
                .filter(media_items::Column::Id.is_in(chunk.to_vec()))
                .all(conn)
                .await?
            {
                media_meta.insert(m.id, (m.title.to_lowercase(), m.sort_title.to_lowercase()));
            }
        }

        let needle = search
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);

        if let Some(ref q) = needle {
            targets.retain(|t| {
                media_meta
                    .get(&t.media_item_id)
                    .is_some_and(|(title, sort_title)| {
                        title.contains(q.as_str()) || sort_title.contains(q.as_str())
                    })
            });
        }

        targets.sort_by(|a, b| {
            let sa = media_meta
                .get(&a.media_item_id)
                .map(|(_, s)| s.as_str())
                .unwrap_or("");
            let sb = media_meta
                .get(&b.media_item_id)
                .map(|(_, s)| s.as_str())
                .unwrap_or("");
            sa.cmp(sb).then_with(|| a.id.cmp(&b.id))
        });

        Ok(targets.into_iter().map(|t| t.id).collect())
    }

    async fn ensure_profiles_cached(
        &self,
        contexts: &[TargetImportContext],
        cache: &mut HashMap<i64, Option<QualityProfile>>,
    ) -> Result<(), CoreError> {
        for ctx in contexts {
            if let Some(pid) = ctx.target.quality_profile_id
                && !cache.contains_key(&pid)
            {
                let profile = match self
                    .quality
                    .get_domain_profile(QualityProfileId::new(pid))
                    .await
                {
                    Ok(p) => Some(p),
                    Err(CoreError::NotFound(_)) => None,
                    Err(err) => return Err(err),
                };
                cache.insert(pid, profile);
            }
        }
        Ok(())
    }

    /// Server-side paginated bulk organize preview across an entire library (or selected targets).
    /// Loads naming config, quality profiles, and compiled ruleset once, then evaluates targets
    /// in SQL-batched chunks with zero disk I/O so 3,000+ item libraries preview cleanly.
    pub async fn preview_organize_bulk(
        &self,
        query: BulkOrganizePreviewQuery,
    ) -> Result<BulkOrganizePreviewResponse, CoreError> {
        let page = query.page.clamp(1, 10_000);
        let page_size = query.page_size.clamp(1, 200);
        let offset = usize::try_from((page - 1).saturating_mul(page_size)).unwrap_or(usize::MAX);
        let limit = page_size as usize;

        let mut cfg = load_media_management_config(&self.config_store).await?;
        cfg.rename_movies = true;
        cfg.rename_episodes = true;

        let candidate_ids = self
            .resolve_bulk_organize_target_ids(
                query.library_id,
                query.target_ids.as_deref(),
                &[],
                query.search.as_deref(),
            )
            .await?;

        if candidate_ids.is_empty() {
            return Ok(BulkOrganizePreviewResponse {
                total_targets_scanned: 0,
                targets_needing_rename: 0,
                files_to_rename: 0,
                clean_targets: 0,
                total: 0,
                page,
                page_size,
                has_more: false,
                items: Vec::new(),
            });
        }

        let ruleset = self.quality.compiled_ruleset().await?;
        let mut profile_cache: HashMap<i64, Option<QualityProfile>> = HashMap::new();

        let mut total_targets_scanned = 0usize;
        let mut targets_needing_rename = 0usize;
        let mut files_to_rename = 0usize;
        let mut clean_targets = 0usize;
        let mut matched_total = 0usize;
        let mut page_items: Vec<BulkOrganizeTargetPreview> = Vec::with_capacity(limit);

        for chunk in candidate_ids.chunks(BULK_PREVIEW_CHUNK_SIZE) {
            let contexts = self.load_target_contexts_batch(chunk).await?;
            self.ensure_profiles_cached(&contexts, &mut profile_cache)
                .await?;

            for ctx in contexts {
                let profile = ctx
                    .target
                    .quality_profile_id
                    .and_then(|pid| profile_cache.get(&pid).and_then(|p| p.as_ref()));
                let all_items =
                    compute_organize_preview_items(&cfg, &ctx, profile, ruleset.as_ref());
                let total_files = all_items.len();
                let changed_items: Vec<OrganizePreviewItem> =
                    all_items.into_iter().filter(|p| p.changed).collect();
                let changed_files = changed_items.len();

                total_targets_scanned += 1;
                if changed_files > 0 {
                    targets_needing_rename += 1;
                    files_to_rename += changed_files;
                } else {
                    clean_targets += 1;
                }

                if query.only_changed && changed_files == 0 {
                    continue;
                }

                let idx = matched_total;
                matched_total += 1;
                if idx >= offset && page_items.len() < limit {
                    page_items.push(BulkOrganizeTargetPreview {
                        version_target_id: VersionTargetId::new(ctx.target.id),
                        media_item_id: MediaItemId::new(ctx.media_item.id),
                        library_id: LibraryId::new(ctx.target.library_id),
                        media_type: ctx.media_item.media_type,
                        title: ctx.media_item.title,
                        year: ctx.media_item.year,
                        label: ctx.target.label,
                        total_files,
                        changed_files,
                        items: changed_items,
                    });
                }
            }
        }

        let has_more = offset + page_items.len() < matched_total;

        Ok(BulkOrganizePreviewResponse {
            total_targets_scanned,
            targets_needing_rename,
            files_to_rename,
            clean_targets,
            total: matched_total,
            page,
            page_size,
            has_more,
            items: page_items,
        })
    }

    async fn apply_organize_loaded_target(
        &self,
        ctx: &TargetImportContext,
        preview: Vec<OrganizePreviewItem>,
        cfg: &MediaManagementConfig,
        enqueue_per_file_refresh: bool,
        emit_media_updated: bool,
    ) -> Result<OrganizeApplyReport, CoreError> {
        let _target_lock = self
            .target_locks
            .lock_target(VersionTargetId::new(ctx.target.id))
            .await;
        let root_path = PathBuf::from(&ctx.root_folder.path);
        let folder_rel = ctx.target.folder_path.clone();

        let preview_clone = preview.clone();
        let root_clone = root_path.clone();
        let cfg_clone = cfg.clone();
        let (planned_moves, initial_skipped, updated_standalone_folder_path) =
            tokio::task::spawn_blocking(move || {
                plan_and_execute_organize_moves(&root_clone, &folder_rel, preview_clone, &cfg_clone)
            })
            .await
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Organize rename panicked: {e}")))??;

        let mut renamed_count = 0usize;
        let skipped_count = initial_skipped;

        if !planned_moves.is_empty() {
            let db_res = self
                .commit_organize_tx(
                    ctx.target.id,
                    ctx.media_item.id,
                    ctx.target.library_id,
                    &ctx.media_item.title,
                    &planned_moves,
                    updated_standalone_folder_path.as_deref(),
                    enqueue_per_file_refresh,
                )
                .await;

            if let Err(err) = db_res {
                let rollback_moves = build_reverse_rollback_moves(&planned_moves);
                let _ = tokio::task::spawn_blocking(move || rollback_two_phase(&rollback_moves))
                    .await;
                return Err(err);
            }

            renamed_count = planned_moves.len();
            let post_moves = planned_moves;
            let root_buf = root_path.clone();
            let post_cfg = cfg.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let perms = post_cfg
                    .set_permissions
                    .then_some((post_cfg.chmod_folder.as_str(), post_cfg.chmod_file.as_str()));
                let chown_group = post_cfg
                    .chown_group
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                for mv in &post_moves {
                    relocate_matching_sidecars(
                        &root_buf,
                        &mv.src_abs,
                        &mv.dest_abs,
                        &post_cfg,
                        perms,
                        chown_group,
                    );
                }
                if post_cfg.delete_empty_folders {
                    for mv in &post_moves {
                        if let Some(old_parent) = mv.src_abs.parent() {
                            prune_empty_dirs_up_to(old_parent, &root_buf);
                        }
                    }
                }
            })
            .await;
        }

        if emit_media_updated && renamed_count > 0 {
            self.events.publish(DomainEvent::MediaUpdated {
                media_item_id: MediaItemId::new(ctx.media_item.id),
                reason: "media.organized".to_string(),
            });
        }

        Ok(OrganizeApplyReport {
            target_id: VersionTargetId::new(ctx.target.id),
            renamed_count,
            skipped_count,
            items: preview,
        })
    }

    pub async fn apply_organize(
        &self,
        target_id: VersionTargetId,
    ) -> Result<OrganizeApplyReport, CoreError> {
        let cfg = load_media_management_config(&self.config_store).await?;
        if cfg.read_only_mode {
            return Err(CoreError::Forbidden(
                "Read-Only Safe Mode is enabled; organize renames are blocked".to_string(),
            ));
        }

        let mut preview_cfg = cfg.clone();
        preview_cfg.rename_movies = true;
        preview_cfg.rename_episodes = true;

        let ctx = self.load_target_context(target_id).await?;
        let profile = match ctx.target.quality_profile_id {
            Some(pid) => Some(
                self.quality
                    .get_domain_profile(QualityProfileId::new(pid))
                    .await?,
            ),
            None => None,
        };
        let ruleset = self.quality.compiled_ruleset().await?;
        let preview =
            compute_organize_preview_items(&preview_cfg, &ctx, profile.as_ref(), ruleset.as_ref());

        self.apply_organize_loaded_target(&ctx, preview, &cfg, true, true)
            .await
    }

    /// Single cancellable bulk organize execution across a library or selected targets.
    /// Reuses config, profiles, and compiled ruleset, checks `CancellationToken` between targets,
    /// continues past per-target disk errors, and coalesces media-server refreshes to one event
    /// per touched root folder.
    pub async fn apply_organize_bulk(
        &self,
        req: BulkOrganizeApplyRequest,
        job_ctx: Option<&JobContext>,
    ) -> Result<BulkOrganizeApplyReport, CoreError> {
        let cfg = load_media_management_config(&self.config_store).await?;
        if cfg.read_only_mode {
            return Err(CoreError::Forbidden(
                "Read-Only Safe Mode is enabled; organize renames are blocked".to_string(),
            ));
        }

        let mut preview_cfg = cfg.clone();
        preview_cfg.rename_movies = true;
        preview_cfg.rename_episodes = true;

        let candidate_ids = self
            .resolve_bulk_organize_target_ids(
                req.library_id,
                req.target_ids.as_deref(),
                &req.exclude_target_ids,
                req.search.as_deref(),
            )
            .await?;

        let total_targets = candidate_ids.len();
        if let Some(jctx) = job_ctx {
            let _ = jctx
                .report_progress(
                    0,
                    total_targets.max(1) as i32,
                    Some(format!(
                        "Scanning {total_targets} title(s) for bulk organize…"
                    )),
                )
                .await;
        }

        let ruleset = self.quality.compiled_ruleset().await?;
        let mut profile_cache: HashMap<i64, Option<QualityProfile>> = HashMap::new();

        let mut processed_targets = 0usize;
        let mut renamed_targets = 0usize;
        let mut renamed_files = 0usize;
        let mut skipped_files = 0usize;
        let mut failed_targets = 0usize;
        let mut cancelled = false;
        let mut failures: Vec<BulkOrganizeTargetFailure> = Vec::new();
        let mut touched_roots: HashMap<i64, (i64, String)> = HashMap::new();
        let mut last_renamed_media_item_id: Option<i64> = None;

        'outer: for chunk in candidate_ids.chunks(BULK_APPLY_CHUNK_SIZE) {
            if job_ctx.is_some_and(|c| c.cancel.is_cancelled()) {
                cancelled = true;
                break 'outer;
            }
            let contexts = self.load_target_contexts_batch(chunk).await?;
            self.ensure_profiles_cached(&contexts, &mut profile_cache)
                .await?;

            for ctx in contexts {
                if job_ctx.is_some_and(|c| c.cancel.is_cancelled()) {
                    cancelled = true;
                    break 'outer;
                }

                let profile = ctx
                    .target
                    .quality_profile_id
                    .and_then(|pid| profile_cache.get(&pid).and_then(|p| p.as_ref()));
                let preview =
                    compute_organize_preview_items(&preview_cfg, &ctx, profile, ruleset.as_ref());

                if preview.iter().any(|p| p.changed) {
                    match self
                        .apply_organize_loaded_target(&ctx, preview, &cfg, false, false)
                        .await
                    {
                        Ok(report) => {
                            if report.renamed_count > 0 {
                                renamed_targets += 1;
                                renamed_files += report.renamed_count;
                                last_renamed_media_item_id = Some(ctx.media_item.id);
                                touched_roots
                                    .entry(ctx.root_folder.id)
                                    .or_insert_with(|| {
                                        (ctx.target.library_id, ctx.root_folder.path.clone())
                                    });
                            }
                            skipped_files += report.skipped_count;
                        }
                        Err(err) => {
                            failed_targets += 1;
                            if failures.len() < MAX_STORED_BULK_FAILURES {
                                failures.push(BulkOrganizeTargetFailure {
                                    version_target_id: VersionTargetId::new(ctx.target.id),
                                    title: ctx.media_item.title.clone(),
                                    error: err.to_string(),
                                });
                            }
                        }
                    }
                }

                processed_targets += 1;
                if let Some(jctx) = job_ctx {
                    let _ = jctx
                        .report_progress(
                            processed_targets as i32,
                            total_targets.max(1) as i32,
                            Some(format!(
                                "Organizing {processed_targets}/{total_targets} · {} ({renamed_files} file(s) renamed)",
                                ctx.media_item.title
                            )),
                        )
                        .await;
                }
            }
        }

        // Coalesce media server refreshes (1 per touched root folder) and emit one coalesced
        // batch `on_rename` notification when files were renamed.
        if !touched_roots.is_empty() || renamed_files > 0 {
            let roots_to_refresh: Vec<(i64, String)> = touched_roots.into_values().collect();
            let _ = self
                .db
                .write_tx(|tx| {
                    let roots = roots_to_refresh.clone();
                    Box::pin(async move {
                        for (library_id, root_path) in roots {
                            OutboxDispatcher::enqueue_in_tx_debounced(
                                tx,
                                OutboxEventInput {
                                    topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                                    dedup_key: Some(hash_dedup_key(
                                        "refresh_bulk_organize",
                                        &root_path,
                                    )),
                                    payload: json!({
                                        "event": "rename",
                                        "library_id": LibraryId::new(library_id),
                                        "path": root_path,
                                    }),
                                },
                                MEDIA_SERVER_REFRESH_DEBOUNCE_SECS,
                            )
                            .await?;
                        }
                        if renamed_files > 0 {
                            OutboxDispatcher::enqueue_in_tx(
                                tx,
                                OutboxEventInput {
                                    topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                                    dedup_key: None,
                                    payload: json!({
                                        "event": "rename",
                                        "title": "Bulk Organize Completed",
                                        "message": format!(
                                            "Renamed {renamed_files} file(s) across {renamed_targets} title(s)"
                                        ),
                                        "renamed": renamed_files,
                                        "renamed_targets": renamed_targets,
                                    }),
                                },
                            )
                            .await?;
                        }
                        Ok::<(), CoreError>(())
                    })
                })
                .await;
        }

        if let Some(mid) = last_renamed_media_item_id {
            self.events.publish(DomainEvent::MediaUpdated {
                media_item_id: MediaItemId::new(mid),
                reason: "media.organized".to_string(),
            });
        }

        if let Some(jctx) = job_ctx {
            let summary_msg = if cancelled {
                format!(
                    "Cancelled after {processed_targets}/{total_targets} title(s): renamed {renamed_files} file(s) across {renamed_targets} title(s)"
                )
            } else if failed_targets > 0 {
                format!(
                    "Renamed {renamed_files} file(s) across {renamed_targets} title(s); {failed_targets} failed"
                )
            } else {
                format!(
                    "Renamed {renamed_files} file(s) across {renamed_targets} title(s)"
                )
            };
            let _ = jctx
                .report_progress(
                    total_targets.max(1) as i32,
                    total_targets.max(1) as i32,
                    Some(summary_msg),
                )
                .await;
        }

        Ok(BulkOrganizeApplyReport {
            total_targets,
            processed_targets,
            renamed_targets,
            renamed_files,
            skipped_files,
            failed_targets,
            cancelled,
            failures,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn commit_organize_tx(
        &self,
        target_id_i64: i64,
        media_item_id: i64,
        library_id: i64,
        media_title: &str,
        planned_moves: &[PlannedOrganizeMove],
        updated_standalone_folder_path: Option<&str>,
        enqueue_media_server_refresh: bool,
    ) -> Result<(), CoreError> {
        let now = Utc::now().fixed_offset();
        let moves_for_tx = planned_moves.to_vec();
        let standalone_path = updated_standalone_folder_path.map(str::to_string);
        let title_owned = media_title.to_string();

        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    let renamed_len = moves_for_tx.len();
                    let mut staged_rows: Vec<(&PlannedOrganizeMove, media_files::Model)> =
                        Vec::with_capacity(renamed_len);

                    // Phase 1: move all affected rows to unique temporary placeholders so
                    // cyclic swaps (a <-> b) and chain renames (a -> b -> c) cannot trigger
                    // `uq_media_files_target_path` violations mid-batch.
                    for mv in &moves_for_tx {
                        let Some(file_row) = media_files::Entity::find_by_id(mv.media_file_id)
                            .one(tx)
                            .await?
                        else {
                            return Err(CoreError::NotFound(format!(
                                "Media file {} disappeared during organize",
                                mv.media_file_id
                            )));
                        };
                        let mut active: media_files::ActiveModel = file_row.into();
                        active.relative_path = Set(format!(
                            ".marquee-org-tmp-{}-{}",
                            mv.media_file_id,
                            Uuid::new_v4().simple()
                        ));
                        let updated = active.update(tx).await?;
                        staged_rows.push((mv, updated));
                    }

                    // Phase 2: apply final destination relative paths and emit audit/outbox rows.
                    for (mv, file_row) in staged_rows {
                        let title = file_row
                            .original_filename
                            .clone()
                            .unwrap_or_else(|| mv.new_rel.clone());
                        let quality = file_row.quality_tier.clone();
                        let cf_score = file_row.custom_format_score;

                        let mut active: media_files::ActiveModel = file_row.into();
                        active.relative_path = Set(mv.new_rel.clone());
                        active.update(tx).await?;

                        activity_history::ActiveModel {
                            event_type: Set(ActivityEventType::Relocated.as_str().to_string()),
                            media_item_id: Set(Some(media_item_id)),
                            version_target_id: Set(Some(target_id_i64)),
                            episode_id: Set(None),
                            tracked_download_id: Set(None),
                            source_title: Set(title.chars().take(512).collect()),
                            quality: Set(quality),
                            custom_format_score: Set(cf_score),
                            protocol: Set(None),
                            indexer_name: Set(None),
                            download_client_name: Set(None),
                            details_json: Set(
                                json!({
                                    "from": mv.old_rel,
                                    "to": mv.new_rel,
                                })
                                .to_string(),
                            ),
                            created_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;

                        if enqueue_media_server_refresh {
                            OutboxDispatcher::enqueue_in_tx_debounced(
                                tx,
                                OutboxEventInput {
                                    topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                                    dedup_key: Some(hash_dedup_key("refresh", &mv.dest_parent_str)),
                                    payload: json!({
                                        "event": "rename",
                                        "library_id": LibraryId::new(library_id),
                                        "media_item_id": MediaItemId::new(media_item_id),
                                        "version_target_id": VersionTargetId::new(target_id_i64),
                                        "path": mv.dest_parent_str,
                                    }),
                                },
                                MEDIA_SERVER_REFRESH_DEBOUNCE_SECS,
                            )
                            .await?;
                        }
                    }
                    if enqueue_media_server_refresh && renamed_len > 0 {
                        OutboxDispatcher::enqueue_in_tx(
                            tx,
                            OutboxEventInput {
                                topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                                dedup_key: Some(format!("rename:target:{target_id_i64}")),
                                payload: json!({
                                    "event": "rename",
                                    "title": title_owned,
                                    "message": format!(
                                        "Renamed {renamed_len} file(s) for '{title_owned}'"
                                    ),
                                    "media_item_id": MediaItemId::new(media_item_id),
                                    "version_target_id": VersionTargetId::new(target_id_i64),
                                    "renamed": renamed_len,
                                }),
                            },
                        )
                        .await?;
                    }
                    if let Some(ref new_folder_path) = standalone_path
                        && let Some(target_row) =
                            version_targets::Entity::find_by_id(target_id_i64)
                                .one(tx)
                                .await?
                        && target_row.folder_path != *new_folder_path
                    {
                        let mut active: version_targets::ActiveModel = target_row.into();
                        active.folder_path = Set(new_folder_path.clone());
                        active.updated_at = Set(now);
                        active.update(tx).await?;
                    }
                    Ok::<(), CoreError>(())
                })
            })
            .await
    }
}

fn plan_and_execute_organize_moves(
    root_path: &Path,
    folder_rel: &str,
    preview: Vec<OrganizePreviewItem>,
    cfg: &marquee_domain::naming::MediaManagementConfig,
) -> Result<(Vec<PlannedOrganizeMove>, usize, Option<String>), CoreError> {
    let (target_dir, is_standalone_file) = resolve_target_base_dir(root_path, folder_rel)?;
    let target_dir_canon = ensure_within_root(root_path, &target_dir)?;

    struct CandidateMove {
        media_file_id: i64,
        old_rel: String,
        new_rel: String,
        src_abs: PathBuf,
        src_canon: PathBuf,
        dest_abs: PathBuf,
    }

    let mut candidates: Vec<CandidateMove> = Vec::new();
    let mut skipped = 0usize;

    for item in preview {
        if !item.changed {
            continue;
        }
        let src_check =
            ensure_within_root(root_path, &target_dir_canon.join(&item.current_relative_path))?;
        let _dest_check = ensure_within_root(
            root_path,
            &target_dir_canon.join(&item.proposed_relative_path),
        )?;
        let Ok(meta) = std::fs::symlink_metadata(&src_check) else {
            skipped += 1;
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            skipped += 1;
            continue;
        }
        let src_abs = target_dir_canon.join(&item.current_relative_path);
        let dest_abs = target_dir_canon.join(&item.proposed_relative_path);
        candidates.push(CandidateMove {
            media_file_id: item.media_file_id.as_i64(),
            old_rel: item.current_relative_path,
            new_rel: item.proposed_relative_path,
            src_abs,
            src_canon: src_check,
            dest_abs,
        });
    }

    let active_src_canons: HashSet<PathBuf> =
        candidates.iter().map(|c| c.src_canon.clone()).collect();
    let mut claimed_dest_keys: HashSet<String> = HashSet::new();
    let mut active: Vec<PlannedOrganizeMove> = Vec::new();

    for cand in candidates {
        let dest_key = cand.dest_abs.to_string_lossy().to_string();
        if !claimed_dest_keys.insert(dest_key) {
            skipped += 1;
            continue;
        }
        if std::fs::symlink_metadata(&cand.dest_abs).is_ok() {
            let is_safe_same_or_swap =
                crate::media_fs::is_case_only_same_file(&cand.src_abs, &cand.dest_abs)
                    || std::fs::canonicalize(&cand.dest_abs)
                        .ok()
                        .is_some_and(|dc| dc == cand.src_canon || active_src_canons.contains(&dc));
            if !is_safe_same_or_swap {
                skipped += 1;
                continue;
            }
        }
        let dest_parent = cand.dest_abs.parent().ok_or_else(|| {
            CoreError::Internal(anyhow::anyhow!(
                "Organize destination '{}' has no parent directory",
                cand.dest_abs.display()
            ))
        })?;
        let tmp_abs = dest_parent.join(format!(".marquee-org-{}", Uuid::new_v4().simple()));
        let dest_parent_str = dest_parent.to_string_lossy().to_string();
        active.push(PlannedOrganizeMove {
            media_file_id: cand.media_file_id,
            old_rel: cand.old_rel,
            new_rel: cand.new_rel,
            src_abs: cand.src_abs,
            tmp_abs,
            dest_abs: cand.dest_abs,
            dest_parent_str,
        });
    }

    if active.is_empty() {
        return Ok((active, skipped, None));
    }

    let perms = cfg
        .set_permissions
        .then_some((cfg.chmod_folder.as_str(), cfg.chmod_file.as_str()));
    let chown_group = cfg
        .chown_group
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    run_two_phase_moves(&active, perms, chown_group)?;

    let updated_folder = if is_standalone_file && let Some(first_mv) = active.first() {
        let root_canon = std::fs::canonicalize(root_path).unwrap_or_else(|_| root_path.to_path_buf());
        first_mv
            .dest_abs
            .strip_prefix(&root_canon)
            .ok()
            .and_then(|p| normalize_rel_path(p).ok())
    } else {
        None
    };

    Ok((active, skipped, updated_folder))
}

fn run_two_phase_moves(
    moves: &[PlannedOrganizeMove],
    perms: Option<(&str, &str)>,
    chown_group: Option<&str>,
) -> Result<(), CoreError> {
    let mut staged: Vec<usize> = Vec::new();
    for (idx, mv) in moves.iter().enumerate() {
        if let Err(err) = atomic_transfer_file_with_group_fallback(
            &mv.src_abs,
            &mv.tmp_abs,
            TransferMode::Move,
            perms,
            chown_group,
        ) {
            for &done_idx in staged.iter().rev() {
                let done_mv = &moves[done_idx];
                let _ = atomic_transfer_file(
                    &done_mv.tmp_abs,
                    &done_mv.src_abs,
                    TransferMode::Move,
                    None,
                );
            }
            return Err(err);
        }
        staged.push(idx);
    }

    let mut finalized: Vec<usize> = Vec::new();
    for (idx, mv) in moves.iter().enumerate() {
        let err_opt = if std::fs::symlink_metadata(&mv.dest_abs).is_ok() {
            Some(CoreError::Conflict(format!(
                "Destination '{}' appeared unexpectedly during organize",
                mv.dest_abs.display()
            )))
        } else {
            atomic_transfer_file_with_group_fallback(
                &mv.tmp_abs,
                &mv.dest_abs,
                TransferMode::Move,
                perms,
                chown_group,
            )
            .err()
        };
        if let Some(err) = err_opt {
            let finalized_slice: Vec<PlannedOrganizeMove> =
                finalized.iter().map(|&i| moves[i].clone()).collect();
            let rollback_pairs = build_reverse_rollback_moves(&finalized_slice);
            let _ = rollback_two_phase(&rollback_pairs);
            for &rem_idx in staged.iter().skip(finalized.len()).rev() {
                let rem_mv = &moves[rem_idx];
                if rem_mv.tmp_abs.exists() {
                    let _ = atomic_transfer_file(
                        &rem_mv.tmp_abs,
                        &rem_mv.src_abs,
                        TransferMode::Move,
                        None,
                    );
                }
            }
            return Err(err);
        }
        finalized.push(idx);
    }
    Ok(())
}

fn build_reverse_rollback_moves(moves: &[PlannedOrganizeMove]) -> Vec<PlannedOrganizeMove> {
    moves
        .iter()
        .rev()
        .map(|m| PlannedOrganizeMove {
            media_file_id: m.media_file_id,
            old_rel: m.old_rel.clone(),
            new_rel: m.new_rel.clone(),
            src_abs: m.dest_abs.clone(),
            tmp_abs: m
                .src_abs
                .parent()
                .unwrap_or(m.src_abs.as_path())
                .join(format!(".marquee-rb-{}", Uuid::new_v4().simple())),
            dest_abs: m.src_abs.clone(),
            dest_parent_str: m.dest_parent_str.clone(),
        })
        .collect()
}

fn rollback_two_phase(moves: &[PlannedOrganizeMove]) -> Result<(), CoreError> {
    for mv in moves {
        if mv.src_abs.exists() {
            let _ = atomic_transfer_file(&mv.src_abs, &mv.tmp_abs, TransferMode::Move, None);
        }
    }
    for mv in moves {
        if mv.tmp_abs.exists() {
            let _ = atomic_transfer_file(&mv.tmp_abs, &mv.dest_abs, TransferMode::Move, None);
        }
    }
    Ok(())
}

fn ensure_unique_relative_in_set(base_rel: &str, used: &mut HashSet<String>) -> String {
    if used.insert(base_rel.to_string()) {
        return base_rel.to_string();
    }
    let rel_path = Path::new(base_rel);
    let parent = rel_path.parent();
    let stem = rel_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("media");
    let ext = rel_path.extension().and_then(|e| e.to_str());
    for n in 2..=999 {
        let name = match ext {
            Some(e) if !e.is_empty() => format!("{stem} ({n}).{e}"),
            _ => format!("{stem} ({n})"),
        };
        let joined = match parent {
            Some(p) if !p.as_os_str().is_empty() => {
                format!("{}/{name}", p.to_string_lossy().replace('\\', "/"))
            }
            _ => name,
        };
        if used.insert(joined.clone()) {
            return joined;
        }
    }
    base_rel.to_string()
}

const SIDECAR_EXTENSIONS: &[&str] = &[
    "srt", "ass", "ssa", "sub", "idx", "vtt", "sup", "nfo", "jpg", "jpeg", "png", "webp",
];

fn relocate_matching_sidecars(
    root_path: &Path,
    src_abs: &Path,
    dest_abs: &Path,
    cfg: &marquee_domain::naming::MediaManagementConfig,
    perms: Option<(&str, &str)>,
    chown_group: Option<&str>,
) {
    let (Some(src_parent), Some(dest_parent)) = (src_abs.parent(), dest_abs.parent()) else {
        return;
    };
    let (Some(old_stem), Some(new_stem)) = (
        src_abs.file_stem().and_then(|s| s.to_str()),
        dest_abs.file_stem().and_then(|s| s.to_str()),
    ) else {
        return;
    };
    if old_stem.is_empty() || new_stem.is_empty() {
        return;
    }

    let mut allowed_exts: HashSet<String> = SIDECAR_EXTENSIONS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    for raw in &cfg.extra_file_extensions {
        let cleaned = raw.trim().trim_start_matches('.').to_ascii_lowercase();
        if !cleaned.is_empty() {
            allowed_exts.insert(cleaned);
        }
    }

    let Ok(entries) = std::fs::read_dir(src_parent) else {
        return;
    };
    for entry in entries.flatten() {
        let sidecar_src = entry.path();
        if sidecar_src == src_abs || sidecar_src == dest_abs {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&sidecar_src) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            continue;
        }
        let Some(ext) = sidecar_src.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !allowed_exts.contains(&ext.to_ascii_lowercase()) {
            continue;
        }
        let Some(fname) = sidecar_src.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if fname.len() <= old_stem.len()
            || !fname.is_char_boundary(old_stem.len())
            || !fname[..old_stem.len()].eq_ignore_ascii_case(old_stem)
        {
            continue;
        }
        let suffix = &fname[old_stem.len()..];
        if !suffix.starts_with('.') {
            continue;
        }

        let sidecar_dest = dest_parent.join(format!("{new_stem}{suffix}"));
        if sidecar_dest == sidecar_src {
            continue;
        }
        let Ok(src_canon) = ensure_within_root(root_path, &sidecar_src) else {
            continue;
        };
        if ensure_within_root(root_path, &sidecar_dest).is_err() {
            continue;
        }

        let mut is_case_only_same = false;
        if std::fs::symlink_metadata(&sidecar_dest).is_ok() {
            is_case_only_same =
                crate::media_fs::is_case_only_same_file(&sidecar_src, &sidecar_dest)
                    || std::fs::canonicalize(&sidecar_dest)
                        .ok()
                        .is_some_and(|dc| dc == src_canon);
            if !is_case_only_same {
                continue;
            }
        }

        let move_res = if is_case_only_same {
            let tmp = dest_parent.join(format!(".marquee-sc-{}", Uuid::new_v4().simple()));
            atomic_transfer_file_with_group_fallback(
                &sidecar_src,
                &tmp,
                TransferMode::Move,
                perms,
                chown_group,
            )
            .and_then(|_| {
                atomic_transfer_file_with_group_fallback(
                    &tmp,
                    &sidecar_dest,
                    TransferMode::Move,
                    perms,
                    chown_group,
                )
            })
        } else {
            atomic_transfer_file_with_group_fallback(
                &sidecar_src,
                &sidecar_dest,
                TransferMode::Move,
                perms,
                chown_group,
            )
        };
        if let Err(err) = move_res {
            tracing::warn!(
                src = %sidecar_src.display(),
                dest = %sidecar_dest.display(),
                error = %err,
                "Failed to relocate matching sidecar during organize"
            );
        }
    }
}

