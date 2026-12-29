//! Bulk paginated organize preview and cancellable bulk organize execution.
//!
//! Owns `preview_organize_bulk`, `apply_organize_bulk`, and target/profile batch loaders on
//! `ImportService`. Does *not* own single-target disk moves (`organize::fs_ops`) or DB commits (`organize::mod`).
//! Invariants: re-acquires per-target lock and reloads fresh `ctx` before applying each changed target;
//! logs bulk outbox errors and emits `DomainEvent::MediaUpdated` for every renamed media item.

use std::collections::{HashMap, HashSet};

use marquee_db::entities::{libraries, media_items, version_targets};
use marquee_domain::quality::QualityProfile;
use marquee_domain::{LibraryId, MediaItemId, QualityProfileId, VersionTargetId};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde_json::json;

use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::jobs::JobContext;
use crate::media_fs::{OUTBOX_TOPIC_NOTIFICATION_DISPATCH, load_media_management_config};
use crate::outbox::{OutboxDispatcher, OutboxEventInput};

use super::super::{
    BulkOrganizeApplyReport, BulkOrganizeApplyRequest, BulkOrganizePreviewQuery,
    BulkOrganizePreviewResponse, BulkOrganizeTargetFailure, BulkOrganizeTargetPreview,
    ImportService, OrganizePreviewItem, TargetImportContext,
};
use super::preview::compute_organize_preview_items;

const BULK_PREVIEW_CHUNK_SIZE: usize = 100;
const BULK_APPLY_CHUNK_SIZE: usize = 100;
const MAX_STORED_BULK_FAILURES: usize = 200;

const MAX_BULK_SEARCH_LEN: usize = 256;

impl ImportService {
    /// Validates bulk organize scope (`library_id`, `target_ids`, `exclude_target_ids`, `search`)
    /// so non-positive, empty, nonexistent, or cross-library IDs fail with `400`/`404`.
    pub async fn validate_bulk_organize_scope(
        &self,
        library_id: Option<LibraryId>,
        target_ids: Option<&[VersionTargetId]>,
        exclude_target_ids: &[VersionTargetId],
        search: Option<&str>,
    ) -> Result<(), CoreError> {
        if let Some(s) = search
            && (s.chars().any(char::is_control) || s.chars().count() > MAX_BULK_SEARCH_LEN)
        {
            return Err(CoreError::validation(
                format!("search must be at most {MAX_BULK_SEARCH_LEN} characters and contain no control characters"),
                Some("search"),
            ));
        }

        let conn = self.db.read().conn();
        if let Some(lid) = library_id {
            if lid.as_i64() <= 0 {
                return Err(CoreError::validation(
                    "library_id must be a positive integer",
                    Some("library_id"),
                ));
            }
            let exists = libraries::Entity::find_by_id(lid.as_i64())
                .one(conn)
                .await?
                .is_some();
            if !exists {
                return Err(CoreError::NotFound(format!(
                    "Library {} not found",
                    lid.as_i64()
                )));
            }
        }

        if let Some(ids) = target_ids {
            if ids.is_empty() {
                return Err(CoreError::validation(
                    "target_ids cannot be empty when specified",
                    Some("target_ids"),
                ));
            }
            let mut deduped = Vec::with_capacity(ids.len());
            for id in ids {
                if id.as_i64() <= 0 {
                    return Err(CoreError::validation(
                        "target_ids entries must be positive integers",
                        Some("target_ids"),
                    ));
                }
                deduped.push(id.as_i64());
            }
            deduped.sort_unstable();
            deduped.dedup();
            let mut found = HashMap::with_capacity(deduped.len());
            for chunk in deduped.chunks(250) {
                for t in version_targets::Entity::find()
                    .filter(version_targets::Column::Id.is_in(chunk.to_vec()))
                    .all(conn)
                    .await?
                {
                    found.insert(t.id, t.library_id);
                }
            }
            for id in deduped {
                match found.get(&id) {
                    None => {
                        return Err(CoreError::NotFound(format!(
                            "Version target {id} not found"
                        )));
                    }
                    Some(&t_lib) if library_id.is_some_and(|lid| t_lib != lid.as_i64()) => {
                        return Err(CoreError::validation(
                            format!(
                                "Version target {id} does not belong to library {}",
                                library_id.unwrap().as_i64()
                            ),
                            Some("target_ids"),
                        ));
                    }
                    Some(_) => {}
                }
            }
        }

        if !exclude_target_ids.is_empty() {
            let mut deduped = Vec::with_capacity(exclude_target_ids.len());
            for id in exclude_target_ids {
                if id.as_i64() <= 0 {
                    return Err(CoreError::validation(
                        "exclude_target_ids entries must be positive integers",
                        Some("exclude_target_ids"),
                    ));
                }
                deduped.push(id.as_i64());
            }
            deduped.sort_unstable();
            deduped.dedup();
            let mut found = HashMap::with_capacity(deduped.len());
            for chunk in deduped.chunks(250) {
                for t in version_targets::Entity::find()
                    .filter(version_targets::Column::Id.is_in(chunk.to_vec()))
                    .all(conn)
                    .await?
                {
                    found.insert(t.id, t.library_id);
                }
            }
            for id in deduped {
                match found.get(&id) {
                    None => {
                        return Err(CoreError::NotFound(format!(
                            "Excluded version target {id} not found"
                        )));
                    }
                    Some(&t_lib) if library_id.is_some_and(|lid| t_lib != lid.as_i64()) => {
                        return Err(CoreError::validation(
                            format!(
                                "Excluded version target {id} does not belong to library {}",
                                library_id.unwrap().as_i64()
                            ),
                            Some("exclude_target_ids"),
                        ));
                    }
                    Some(_) => {}
                }
            }
        }

        Ok(())
    }

    async fn resolve_bulk_organize_target_ids(
        &self,
        library_id: Option<LibraryId>,
        target_ids: Option<&[VersionTargetId]>,
        exclude_target_ids: &[VersionTargetId],
        search: Option<&str>,
    ) -> Result<Vec<i64>, CoreError> {
        self.validate_bulk_organize_scope(library_id, target_ids, exclude_target_ids, search)
            .await?;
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
                    .get_effective_domain_profile(QualityProfileId::new(pid))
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
        let bad_groups = self.quality.active_bad_groups().await;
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
                let all_items = compute_organize_preview_items(
                    &cfg,
                    &ctx,
                    profile,
                    ruleset.as_ref(),
                    &bad_groups,
                );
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

    /// Single cancellable bulk organize execution across a library or selected targets.
    /// Batch loads identify changed candidates, then each changed target acquires its lock
    /// and reloads fresh state before executing disk moves and DB updates.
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
        let bad_groups = self.quality.active_bad_groups().await;
        let mut profile_cache: HashMap<i64, Option<QualityProfile>> = HashMap::new();

        let mut processed_targets = 0usize;
        let mut renamed_targets = 0usize;
        let mut renamed_files = 0usize;
        let mut skipped_files = 0usize;
        let mut failed_targets = 0usize;
        let mut cancelled = false;
        let mut failures: Vec<BulkOrganizeTargetFailure> = Vec::new();
        let mut renamed_media_item_ids: HashSet<i64> = HashSet::new();

        'outer: for chunk in candidate_ids.chunks(BULK_APPLY_CHUNK_SIZE) {
            if job_ctx.is_some_and(|c| c.cancel.is_cancelled()) {
                cancelled = true;
                break 'outer;
            }
            let contexts = self.load_target_contexts_batch(chunk).await?;
            self.ensure_profiles_cached(&contexts, &mut profile_cache)
                .await?;

            for batch_ctx in contexts {
                if job_ctx.is_some_and(|c| c.cancel.is_cancelled()) {
                    cancelled = true;
                    break 'outer;
                }

                let profile = batch_ctx
                    .target
                    .quality_profile_id
                    .and_then(|pid| profile_cache.get(&pid).and_then(|p| p.as_ref()));
                let initial_preview = compute_organize_preview_items(
                    &preview_cfg,
                    &batch_ctx,
                    profile,
                    ruleset.as_ref(),
                    &bad_groups,
                );

                if initial_preview.iter().any(|p| p.changed) {
                    let tid = VersionTargetId::new(batch_ctx.target.id);
                    let res = async {
                        let _target_lock = self.target_locks.lock_target(tid).await;
                        let fresh_ctx = self.load_target_context(tid).await?;
                        let fresh_profile = match fresh_ctx.target.quality_profile_id {
                            Some(pid) => match profile_cache.get(&pid) {
                                Some(cached) => cached.clone(),
                                None => match self
                                    .quality
                                    .get_effective_domain_profile(QualityProfileId::new(pid))
                                    .await
                                {
                                    Ok(p) => Some(p),
                                    Err(CoreError::NotFound(_)) => None,
                                    Err(e) => return Err(e),
                                },
                            },
                            None => None,
                        };
                        let fresh_preview = compute_organize_preview_items(
                            &preview_cfg,
                            &fresh_ctx,
                            fresh_profile.as_ref(),
                            ruleset.as_ref(),
                            &bad_groups,
                        );
                        if !fresh_preview.iter().any(|p| p.changed) {
                            return Ok((fresh_ctx, None));
                        }
                        let root_path_for_outbox = fresh_ctx.root_folder.path.clone();
                        let report = self
                            .apply_organize_locked_target(
                                &fresh_ctx,
                                fresh_preview,
                                &cfg,
                                false,
                                false,
                                Some(root_path_for_outbox.as_str()),
                            )
                            .await?;
                        Ok::<_, CoreError>((fresh_ctx, Some(report)))
                    }
                    .await;

                    match res {
                        Ok((fresh_ctx, Some(report))) => {
                            if report.renamed_count > 0 {
                                renamed_targets += 1;
                                renamed_files += report.renamed_count;
                                renamed_media_item_ids.insert(fresh_ctx.media_item.id);
                            }
                            skipped_files += report.skipped_count;
                        }
                        Ok((_, None)) => {}
                        Err(err) => {
                            failed_targets += 1;
                            if failures.len() < MAX_STORED_BULK_FAILURES {
                                failures.push(BulkOrganizeTargetFailure {
                                    version_target_id: tid,
                                    title: batch_ctx.media_item.title.clone(),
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
                                batch_ctx.media_item.title
                            )),
                        )
                        .await;
                }
            }
        }

        if renamed_files > 0
            && let Err(err) = self
                .db
                .write_tx_retry(|tx| {
                    Box::pin(async move {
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
                        Ok::<(), CoreError>(())
                    })
                })
                .await
        {
            tracing::warn!(
                error = %err,
                renamed_files,
                renamed_targets,
                "Failed enqueueing bulk organize notification outbox event"
            );
        }

        for mid in renamed_media_item_ids {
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
}
