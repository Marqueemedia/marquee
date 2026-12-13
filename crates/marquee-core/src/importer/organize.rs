use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::Utc;
use marquee_db::entities::{activity_history, episodes, media_files, version_targets};
use marquee_domain::{
    ActivityEventType, LibraryId, MediaFileId, MediaItemId, QualityProfileId, VersionTargetId,
};
use marquee_integrations::mediainfo::ProbedMediaInfo;
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use serde_json::json;
use uuid::Uuid;

use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::media_fs::{
    OUTBOX_TOPIC_MEDIA_SERVER_REFRESH, TransferMode, atomic_transfer_file, ensure_within_root,
    extract_file_metadata, hash_dedup_key, load_media_management_config, normalize_rel_path,
    prune_empty_dirs_up_to, resolve_target_base_dir,
};
use crate::outbox::{OutboxDispatcher, OutboxEventInput};

use super::naming::{build_naming_context, render_relative_path};
use super::{ImportService, OrganizeApplyReport, OrganizePreviewItem};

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
                profile.as_ref(),
                Some(ruleset.as_ref()),
            );

            let naming_ctx = build_naming_context(
                &ctx,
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

            let base_rel = render_relative_path(&cfg, &ctx, &matched_eps, &naming_ctx, ext);
            let proposed = ensure_unique_relative_in_set(&base_rel, &mut used_proposals);
            let changed = proposed != file.relative_path;

            items.push(OrganizePreviewItem {
                media_file_id: MediaFileId::new(file.id),
                current_relative_path: file.relative_path.clone(),
                proposed_relative_path: proposed,
                changed,
            });
        }

        Ok(items)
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

        let preview = self.preview_organize(target_id).await?;
        let ctx = self.load_target_context(target_id).await?;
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
                    &planned_moves,
                    updated_standalone_folder_path.as_deref(),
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
                for mv in &post_moves {
                    relocate_matching_sidecars(&root_buf, &mv.src_abs, &mv.dest_abs, &post_cfg, perms);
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

        if renamed_count > 0 {
            self.events.publish(DomainEvent::MediaUpdated {
                media_item_id: MediaItemId::new(ctx.media_item.id),
                reason: "media.organized".to_string(),
            });
        }

        Ok(OrganizeApplyReport {
            target_id,
            renamed_count,
            skipped_count,
            items: preview,
        })
    }

    async fn commit_organize_tx(
        &self,
        target_id_i64: i64,
        media_item_id: i64,
        library_id: i64,
        planned_moves: &[PlannedOrganizeMove],
        updated_standalone_folder_path: Option<&str>,
    ) -> Result<(), CoreError> {
        let now = Utc::now().fixed_offset();
        let moves_for_tx = planned_moves.to_vec();
        let standalone_path = updated_standalone_folder_path.map(str::to_string);

        self.db
            .write_tx(|tx| {
                Box::pin(async move {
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

                        OutboxDispatcher::enqueue_in_tx(
                            tx,
                            OutboxEventInput {
                                topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                                dedup_key: Some(hash_dedup_key("refresh", &mv.dest_parent_str)),
                                payload: json!({
                                    "library_id": LibraryId::new(library_id),
                                    "media_item_id": MediaItemId::new(media_item_id),
                                    "version_target_id": VersionTargetId::new(target_id_i64),
                                    "path": mv.dest_parent_str,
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
            let is_safe_same_or_swap = std::fs::canonicalize(&cand.dest_abs)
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
    run_two_phase_moves(&active, perms)?;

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
) -> Result<(), CoreError> {
    let mut staged: Vec<usize> = Vec::new();
    for (idx, mv) in moves.iter().enumerate() {
        if let Err(err) =
            atomic_transfer_file(&mv.src_abs, &mv.tmp_abs, TransferMode::Move, perms)
        {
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
            atomic_transfer_file(&mv.tmp_abs, &mv.dest_abs, TransferMode::Move, perms).err()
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
            is_case_only_same = std::fs::canonicalize(&sidecar_dest)
                .ok()
                .is_some_and(|dc| dc == src_canon);
            if !is_case_only_same {
                continue;
            }
        }

        let move_res = if is_case_only_same {
            let tmp = dest_parent.join(format!(".marquee-sc-{}", Uuid::new_v4().simple()));
            atomic_transfer_file(&sidecar_src, &tmp, TransferMode::Move, perms).and_then(|_| {
                atomic_transfer_file(&tmp, &sidecar_dest, TransferMode::Move, perms)
            })
        } else {
            atomic_transfer_file(&sidecar_src, &sidecar_dest, TransferMode::Move, perms)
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

