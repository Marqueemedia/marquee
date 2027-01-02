//! Two-phase disk rename execution, rollback, and sibling-safe sidecar relocation for organize.
//!
//! Owns `plan_and_execute_organize_moves`, `run_two_phase_moves`, `build_reverse_rollback_moves`,
//! `rollback_two_phase`, and `relocate_matching_sidecars_batch`. Does *not* own preview generation
//! (`organize::preview`) or DB commits (`organize::mod`).
//! Invariants: Phase 1 stages without `chmod`/`chown`; Phase 2 uses `noreplace` and propagates
//! `ENAMETOOLONG`-truncated `actual_dest` back to DB commits; sidecars relocate in two phases.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use marquee_domain::naming::MediaManagementConfig;
use uuid::Uuid;

use crate::error::CoreError;
use crate::media_fs::{
    atomic_move_noreplace_with_group_fallback, ensure_within_root, is_case_only_same_file,
    normalize_rel_path, resolve_target_base_dir,
};

use super::super::OrganizePreviewItem;
use super::super::transfer::{
    append_rollback_warning, sanitize_and_cap_sidecar_name, sidecar_belongs_to_sibling_video,
};
use super::PlannedOrganizeMove;

const SIDECAR_EXTENSIONS: &[&str] = &[
    "srt", "ass", "ssa", "sub", "idx", "vtt", "sup", "nfo", "jpg", "jpeg", "png", "webp",
];

fn validate_leaf_skipping_symlink(
    root_path: &Path,
    candidate: &Path,
) -> Result<Option<PathBuf>, CoreError> {
    if let Some(parent) = candidate.parent() {
        ensure_within_root(root_path, parent)?;
    }
    match std::fs::symlink_metadata(candidate) {
        Ok(meta) if meta.file_type().is_symlink() => Ok(None),
        Ok(meta) if !meta.file_type().is_file() => Ok(None),
        Ok(_) => Ok(Some(ensure_within_root(root_path, candidate)?)),
        Err(_) => Ok(None),
    }
}

pub(super) fn plan_and_execute_organize_moves(
    root_path: &Path,
    folder_rel: &str,
    preview: Vec<OrganizePreviewItem>,
    cfg: &MediaManagementConfig,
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
        let src_candidate = target_dir_canon.join(&item.current_relative_path);
        let Some(src_check) = validate_leaf_skipping_symlink(root_path, &src_candidate)? else {
            skipped += 1;
            continue;
        };
        let _dest_check = ensure_within_root(
            root_path,
            &target_dir_canon.join(&item.proposed_relative_path),
        )?;
        let dest_abs = target_dir_canon.join(&item.proposed_relative_path);
        candidates.push(CandidateMove {
            media_file_id: item.media_file_id.as_i64(),
            old_rel: item.current_relative_path,
            new_rel: item.proposed_relative_path,
            src_abs: src_candidate,
            src_canon: src_check,
            dest_abs,
        });
    }

    let mut claimed_dest_keys: HashSet<String> = HashSet::new();
    let mut active: Vec<PlannedOrganizeMove> = Vec::new();
    let mut active_src_canons: Vec<PathBuf> = Vec::new();

    for cand in candidates {
        // Use case-folded keys so case-insensitive mounts (SMB/NTFS/APFS) never stage two
        // candidates onto the same destination slot.
        let dest_key = cand.dest_abs.to_string_lossy().to_ascii_lowercase();
        if !claimed_dest_keys.insert(dest_key) {
            skipped += 1;
            continue;
        }
        let dest_parent = cand.dest_abs.parent().ok_or_else(|| {
            CoreError::Internal(anyhow::anyhow!(
                "Organize destination '{}' has no parent directory",
                cand.dest_abs.display()
            ))
        })?;
        let dest_parent_str = dest_parent.to_string_lossy().to_string();
        let old_parent_str = cand
            .src_abs
            .parent()
            .unwrap_or(cand.src_abs.as_path())
            .to_string_lossy()
            .to_string();
        let tmp_abs = dest_parent.join(format!(".marquee-org-{}", Uuid::new_v4().simple()));
        active_src_canons.push(cand.src_canon);
        active.push(PlannedOrganizeMove {
            media_file_id: cand.media_file_id,
            old_rel: cand.old_rel,
            new_rel: cand.new_rel,
            src_abs: cand.src_abs,
            tmp_abs,
            dest_abs: cand.dest_abs,
            old_parent_str,
            dest_parent_str,
        });
    }

    // Iteratively prune to a fixed point so if a chain tail `B -> C` is blocked by an
    // unrelated file `C`, `A -> B` is also pruned instead of failing Phase 2 with EEXIST.
    // Never treat an untracked hardlink sharing an inode as a safe swap target.
    loop {
        let surviving_src_canons: HashSet<PathBuf> = active_src_canons.iter().cloned().collect();
        let surviving_src_abs_lower: HashSet<String> = active
            .iter()
            .map(|m| m.src_abs.to_string_lossy().to_ascii_lowercase())
            .collect();
        let mut next_active = Vec::with_capacity(active.len());
        let mut next_canons = Vec::with_capacity(active_src_canons.len());
        let mut removed_any = false;
        for (mv, src_canon) in active.into_iter().zip(active_src_canons) {
            let keep = if std::fs::symlink_metadata(&mv.dest_abs).is_err() {
                true
            } else {
                let dest_lower = mv.dest_abs.to_string_lossy().to_ascii_lowercase();
                is_case_only_same_file(&mv.src_abs, &mv.dest_abs)
                    || surviving_src_abs_lower.contains(&dest_lower)
                    || std::fs::canonicalize(&mv.dest_abs)
                        .ok()
                        .is_some_and(|dc| dc == src_canon || surviving_src_canons.contains(&dc))
            };
            if keep {
                next_active.push(mv);
                next_canons.push(src_canon);
            } else {
                skipped += 1;
                removed_any = true;
            }
        }
        active = next_active;
        active_src_canons = next_canons;
        if !removed_any {
            break;
        }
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
    run_two_phase_moves(&mut active, &target_dir_canon, perms, chown_group)?;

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
    moves: &mut [PlannedOrganizeMove],
    target_dir_canon: &Path,
    perms: Option<(&str, &str)>,
    chown_group: Option<&str>,
) -> Result<(), CoreError> {
    // Phase 1: stage without applying chmod/chown so a failure before Phase 2 rolls back cleanly.
    let mut staged: Vec<usize> = Vec::new();
    for (idx, mv) in moves.iter().enumerate() {
        if let Err(err) = atomic_move_noreplace_with_group_fallback(&mv.src_abs, &mv.tmp_abs, None, None)
        {
            let mut rb_failures = Vec::new();
            for &done_idx in staged.iter().rev() {
                let done_mv = &moves[done_idx];
                if std::fs::symlink_metadata(&done_mv.src_abs).is_ok() {
                    let msg = format!(
                        "restore '{}' -> '{}' skipped because destination already exists (temp file preserved)",
                        done_mv.tmp_abs.display(),
                        done_mv.src_abs.display()
                    );
                    tracing::error!(
                        tmp = %done_mv.tmp_abs.display(),
                        src = %done_mv.src_abs.display(),
                        "{msg}"
                    );
                    rb_failures.push(msg);
                    continue;
                }
                if let Err(rb_err) = atomic_move_noreplace_with_group_fallback(
                    &done_mv.tmp_abs,
                    &done_mv.src_abs,
                    None,
                    None,
                ) {
                    tracing::error!(
                        tmp = %done_mv.tmp_abs.display(),
                        src = %done_mv.src_abs.display(),
                        error = %rb_err,
                        "Failed restoring staged organize temp file during Phase 1 rollback"
                    );
                    rb_failures.push(format!(
                        "restore '{}' -> '{}': {rb_err}",
                        done_mv.tmp_abs.display(),
                        done_mv.src_abs.display()
                    ));
                }
            }
            return Err(append_rollback_warning(err, &rb_failures));
        }
        staged.push(idx);
    }

    // Phase 2: move with RENAME_NOREPLACE, apply permissions/group, and capture any
    // ENAMETOOLONG-truncated `actual_dest` so DB, sidecars, and rollback stay 100% synced.
    let mut finalized: Vec<usize> = Vec::new();
    let mut claimed_final: HashSet<String> = HashSet::new();
    for idx in 0..moves.len() {
        let tmp_abs = moves[idx].tmp_abs.clone();
        let dest_abs = moves[idx].dest_abs.clone();
        let res = atomic_move_noreplace_with_group_fallback(&tmp_abs, &dest_abs, perms, chown_group);
        match res {
            Ok((_, actual_dest)) => {
                let key = actual_dest.to_string_lossy().to_ascii_lowercase();
                if !claimed_final.insert(key) {
                    let err = CoreError::Conflict(format!(
                        "Organize destination collision at '{}' after filename truncation",
                        actual_dest.display()
                    ));
                    // Put the collided file back into its temp slot before rolling back.
                    let mut rb_failures = Vec::new();
                    if std::fs::symlink_metadata(&tmp_abs).is_ok() {
                        rb_failures.push(format!(
                            "restore collided '{}' -> '{}' skipped because temp slot already exists",
                            actual_dest.display(),
                            tmp_abs.display()
                        ));
                    } else if let Err(rb_err) = atomic_move_noreplace_with_group_fallback(
                        &actual_dest,
                        &tmp_abs,
                        None,
                        None,
                    ) {
                        tracing::error!(
                            src = %actual_dest.display(),
                            tmp = %tmp_abs.display(),
                            error = %rb_err,
                            "Failed restoring collided destination back to temp slot"
                        );
                        rb_failures.push(format!(
                            "restore collided '{}' -> '{}': {rb_err}",
                            actual_dest.display(),
                            tmp_abs.display()
                        ));
                    }
                    let finalized_slice: Vec<PlannedOrganizeMove> =
                        finalized.iter().map(|&i| moves[i].clone()).collect();
                    let rollback_pairs = build_reverse_rollback_moves(&finalized_slice);
                    rb_failures.extend(rollback_two_phase(&rollback_pairs));
                    for &rem_idx in staged.iter().skip(finalized.len()).rev() {
                        let rem_mv = &moves[rem_idx];
                        if std::fs::symlink_metadata(&rem_mv.tmp_abs).is_ok() {
                            if std::fs::symlink_metadata(&rem_mv.src_abs).is_ok() {
                                rb_failures.push(format!(
                                    "restore '{}' -> '{}' skipped because destination already exists (temp file preserved)",
                                    rem_mv.tmp_abs.display(),
                                    rem_mv.src_abs.display()
                                ));
                            } else if let Err(rb_err) = atomic_move_noreplace_with_group_fallback(
                                &rem_mv.tmp_abs,
                                &rem_mv.src_abs,
                                None,
                                None,
                            ) {
                                tracing::error!(
                                    tmp = %rem_mv.tmp_abs.display(),
                                    src = %rem_mv.src_abs.display(),
                                    error = %rb_err,
                                    "Failed restoring staged organize temp file after collision rollback"
                                );
                                rb_failures.push(format!(
                                    "restore '{}' -> '{}': {rb_err}",
                                    rem_mv.tmp_abs.display(),
                                    rem_mv.src_abs.display()
                                ));
                            }
                        }
                    }
                    return Err(append_rollback_warning(err, &rb_failures));
                }
                if actual_dest != dest_abs {
                    if let Ok(rel) = actual_dest.strip_prefix(target_dir_canon)
                        && let Ok(norm) = normalize_rel_path(rel)
                    {
                        moves[idx].new_rel = norm;
                    }
                    if let Some(parent) = actual_dest.parent() {
                        moves[idx].dest_parent_str = parent.to_string_lossy().to_string();
                    }
                    moves[idx].dest_abs = actual_dest;
                }
                finalized.push(idx);
            }
            Err(err) => {
                let finalized_slice: Vec<PlannedOrganizeMove> =
                    finalized.iter().map(|&i| moves[i].clone()).collect();
                let rollback_pairs = build_reverse_rollback_moves(&finalized_slice);
                let mut rb_failures = rollback_two_phase(&rollback_pairs);
                for &rem_idx in staged.iter().skip(finalized.len()).rev() {
                    let rem_mv = &moves[rem_idx];
                    if std::fs::symlink_metadata(&rem_mv.tmp_abs).is_ok() {
                        if std::fs::symlink_metadata(&rem_mv.src_abs).is_ok() {
                            rb_failures.push(format!(
                                "restore '{}' -> '{}' skipped because destination already exists (temp file preserved)",
                                rem_mv.tmp_abs.display(),
                                rem_mv.src_abs.display()
                            ));
                        } else if let Err(rb_err) = atomic_move_noreplace_with_group_fallback(
                            &rem_mv.tmp_abs,
                            &rem_mv.src_abs,
                            None,
                            None,
                        ) {
                            tracing::error!(
                                tmp = %rem_mv.tmp_abs.display(),
                                src = %rem_mv.src_abs.display(),
                                error = %rb_err,
                                "Failed restoring staged organize temp file during Phase 2 rollback"
                            );
                            rb_failures.push(format!(
                                "restore '{}' -> '{}': {rb_err}",
                                rem_mv.tmp_abs.display(),
                                rem_mv.src_abs.display()
                            ));
                        }
                    }
                }
                return Err(append_rollback_warning(err, &rb_failures));
            }
        }
    }
    Ok(())
}

pub(super) fn build_reverse_rollback_moves(
    moves: &[PlannedOrganizeMove],
) -> Vec<PlannedOrganizeMove> {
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
            old_parent_str: m.dest_parent_str.clone(),
            dest_parent_str: m.old_parent_str.clone(),
        })
        .collect()
}

pub(super) fn rollback_two_phase(moves: &[PlannedOrganizeMove]) -> Vec<String> {
    let mut failures = Vec::new();
    let mut staged_indices = Vec::new();
    for (idx, mv) in moves.iter().enumerate() {
        if std::fs::symlink_metadata(&mv.src_abs).is_ok() {
            match atomic_move_noreplace_with_group_fallback(&mv.src_abs, &mv.tmp_abs, None, None) {
                Ok(_) => staged_indices.push(idx),
                Err(err) => {
                    tracing::error!(
                        src = %mv.src_abs.display(),
                        tmp = %mv.tmp_abs.display(),
                        error = %err,
                        "Failed staging organize rollback move"
                    );
                    failures.push(format!(
                        "stage rollback '{}' -> '{}': {err}",
                        mv.src_abs.display(),
                        mv.tmp_abs.display()
                    ));
                }
            }
        }
    }
    for idx in staged_indices {
        let mv = &moves[idx];
        if std::fs::symlink_metadata(&mv.tmp_abs).is_ok() {
            if std::fs::symlink_metadata(&mv.dest_abs).is_ok() {
                let msg = format!(
                    "finalize rollback '{}' -> '{}' skipped because destination was not vacated (temp file preserved)",
                    mv.tmp_abs.display(),
                    mv.dest_abs.display()
                );
                tracing::error!(
                    tmp = %mv.tmp_abs.display(),
                    dest = %mv.dest_abs.display(),
                    "{msg}"
                );
                failures.push(msg);
                continue;
            }
            if let Err(err) =
                atomic_move_noreplace_with_group_fallback(&mv.tmp_abs, &mv.dest_abs, None, None)
            {
                tracing::error!(
                    tmp = %mv.tmp_abs.display(),
                    dest = %mv.dest_abs.display(),
                    error = %err,
                    "Failed finalizing organize rollback move"
                );
                failures.push(format!(
                    "finalize rollback '{}' -> '{}': {err}",
                    mv.tmp_abs.display(),
                    mv.dest_abs.display()
                ));
            }
        }
    }
    failures
}

/// Relocates matching subtitles/NFOs/artwork for all organized moves in a single two-phase batch
/// so cyclic swaps (`A <-> B`) and chain renames (`A -> B -> C`) keep every subtitle attached
/// to its own episode, while never stealing sibling media's sidecars or exceeding 255 bytes.
pub(super) fn relocate_matching_sidecars_batch(
    root_path: &Path,
    moves: &[PlannedOrganizeMove],
    cfg: &MediaManagementConfig,
    perms: Option<(&str, &str)>,
    chown_group: Option<&str>,
) {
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

    struct SidecarMove {
        src_abs: PathBuf,
        tmp_abs: PathBuf,
        dest_abs: PathBuf,
    }

    let mut dir_cache: std::collections::HashMap<PathBuf, Vec<PathBuf>> =
        std::collections::HashMap::new();
    let mut collected: Vec<SidecarMove> = Vec::new();
    let mut claimed_src: HashSet<String> = HashSet::new();
    let mut claimed_dest: HashSet<String> = HashSet::new();

    for mv in moves {
        let (Some(src_parent), Some(dest_parent)) = (mv.src_abs.parent(), mv.dest_abs.parent())
        else {
            continue;
        };
        let (Some(old_stem), Some(new_stem)) = (
            mv.src_abs.file_stem().and_then(|s| s.to_str()),
            mv.dest_abs.file_stem().and_then(|s| s.to_str()),
        ) else {
            continue;
        };
        if old_stem.is_empty() || new_stem.is_empty() {
            continue;
        }
        let own_stem_lower = old_stem.to_ascii_lowercase();
        let mut entries = dir_cache
            .entry(src_parent.to_path_buf())
            .or_insert_with(|| {
                std::fs::read_dir(src_parent)
                    .ok()
                    .into_iter()
                    .flatten()
                    .filter_map(Result::ok)
                    .filter(|e| e.file_type().is_ok_and(|ft| !ft.is_symlink() && ft.is_file()))
                    .map(|e| e.path())
                    .collect()
            })
            .clone();
        // Also inspect immediate `Subs/` and `Subtitles/` subdirectories (skipping symlinks) so
        // Organize stays in lockstep with target relocation and `SubtitleFileLifecycleHook`.
        for subdir_name in ["Subs", "Subtitles"] {
            let subdir = src_parent.join(subdir_name);
            let sub_entries = dir_cache.entry(subdir.clone()).or_insert_with(|| {
                if !std::fs::symlink_metadata(&subdir).is_ok_and(|m| m.is_dir()) {
                    return Vec::new();
                }
                std::fs::read_dir(&subdir)
                    .ok()
                    .into_iter()
                    .flatten()
                    .filter_map(Result::ok)
                    .filter(|e| e.file_type().is_ok_and(|ft| !ft.is_symlink() && ft.is_file()))
                    .map(|e| e.path())
                    .collect()
            });
            entries.extend(sub_entries.iter().cloned());
        }

        // Exclude sidecars owned by a longer sibling video stem in the same directory
        // (ignoring batch `dest_abs` paths since video moves already completed before this runs).
        let batch_dests_lower: HashSet<String> = moves
            .iter()
            .map(|m| m.dest_abs.to_string_lossy().to_ascii_lowercase())
            .collect();
        let mut other_video_stems_lower: Vec<String> = entries
            .iter()
            .filter(|p| {
                p.as_path() != mv.src_abs.as_path()
                    && !batch_dests_lower.contains(&p.to_string_lossy().to_ascii_lowercase())
            })
            .filter(|p| marquee_domain::parser::is_video_file(p))
            .filter_map(|p| p.file_stem().and_then(|s| s.to_str()))
            .map(|s| s.to_ascii_lowercase())
            .filter(|s| s.len() > own_stem_lower.len() && s.starts_with(&own_stem_lower))
            .collect();
        for other_mv in moves {
            if other_mv.src_abs != mv.src_abs
                && other_mv.src_abs.parent() == Some(src_parent)
                && let Some(os) = other_mv.src_abs.file_stem().and_then(|s| s.to_str())
            {
                let os_low = os.to_ascii_lowercase();
                if os_low.len() > own_stem_lower.len()
                    && os_low.starts_with(&own_stem_lower)
                    && !other_video_stems_lower.contains(&os_low)
                {
                    other_video_stems_lower.push(os_low);
                }
            }
        }

        for sidecar_src in entries.iter() {
            if sidecar_src == &mv.src_abs || sidecar_src == &mv.dest_abs {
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
            let fname_lower = fname.to_ascii_lowercase();
            if sidecar_belongs_to_sibling_video(
                &fname_lower,
                &own_stem_lower,
                &other_video_stems_lower,
            ) {
                continue;
            }
            let suffix = &fname[old_stem.len()..];
            let Some(stripped_suffix) = suffix.strip_prefix('.') else {
                continue;
            };
            let dest_name = sanitize_and_cap_sidecar_name(new_stem, stripped_suffix);
            let rel_subdir = sidecar_src
                .parent()
                .and_then(|p| p.strip_prefix(src_parent).ok())
                .filter(|p| !p.as_os_str().is_empty());
            let sidecar_dest_parent = match rel_subdir {
                Some(sub) => dest_parent.join(sub),
                None => dest_parent.to_path_buf(),
            };
            let sidecar_dest = sidecar_dest_parent.join(dest_name);
            if sidecar_dest == *sidecar_src {
                continue;
            }
            if ensure_within_root(root_path, sidecar_src).is_err()
                || ensure_within_root(root_path, &sidecar_dest).is_err()
            {
                continue;
            }
            if rel_subdir.is_some()
                && !std::fs::symlink_metadata(&sidecar_dest_parent).is_ok_and(|m| m.is_dir())
                && let Err(e) = std::fs::create_dir_all(&sidecar_dest_parent)
            {
                tracing::warn!(
                    dir = %sidecar_dest_parent.display(),
                    error = %e,
                    "Failed creating destination subtitle subdirectory during organize"
                );
                continue;
            }
            let src_key = sidecar_src.to_string_lossy().to_ascii_lowercase();
            let dest_key = sidecar_dest.to_string_lossy().to_ascii_lowercase();
            if claimed_src.contains(&src_key) || claimed_dest.contains(&dest_key) {
                continue;
            }
            claimed_src.insert(src_key);
            claimed_dest.insert(dest_key);
            let tmp_abs = sidecar_dest_parent.join(format!(".marquee-sc-{}", Uuid::new_v4().simple()));
            collected.push(SidecarMove {
                src_abs: sidecar_src.clone(),
                tmp_abs,
                dest_abs: sidecar_dest,
            });
        }
    }

    // Iteratively prune sidecars whose destination collides with an unrelated non-batch file
    // (or a previously pruned sidecar in a chain rename) to a fixed point.
    let mut active_moves = collected;
    loop {
        let surviving_src: HashSet<String> = active_moves
            .iter()
            .map(|sm| sm.src_abs.to_string_lossy().to_ascii_lowercase())
            .collect();
        let mut next = Vec::with_capacity(active_moves.len());
        let mut removed_any = false;
        for sm in active_moves {
            let keep = if std::fs::symlink_metadata(&sm.dest_abs).is_err() {
                true
            } else {
                let dest_key = sm.dest_abs.to_string_lossy().to_ascii_lowercase();
                surviving_src.contains(&dest_key) || is_case_only_same_file(&sm.src_abs, &sm.dest_abs)
            };
            if keep {
                next.push(sm);
            } else {
                removed_any = true;
            }
        }
        active_moves = next;
        if !removed_any {
            break;
        }
    }
    if active_moves.is_empty() {
        return;
    }

    // Phase 1: stage sidecars without perms.
    let mut staged: Vec<usize> = Vec::new();
    for (idx, sm) in active_moves.iter().enumerate() {
        match atomic_move_noreplace_with_group_fallback(&sm.src_abs, &sm.tmp_abs, None, None) {
            Ok(_) => staged.push(idx),
            Err(err) => {
                tracing::warn!(
                    src = %sm.src_abs.display(),
                    dest = %sm.dest_abs.display(),
                    error = %err,
                    "Failed staging sidecar during organize"
                );
            }
        }
    }

    // Phase 2: finalize staged sidecars.
    for idx in staged {
        let sm = &active_moves[idx];
        if let Err(err) =
            atomic_move_noreplace_with_group_fallback(&sm.tmp_abs, &sm.dest_abs, perms, chown_group)
        {
            tracing::warn!(
                src = %sm.src_abs.display(),
                dest = %sm.dest_abs.display(),
                error = %err,
                "Failed finalizing sidecar move during organize; attempting restore"
            );
            if std::fs::symlink_metadata(&sm.src_abs).is_ok() {
                tracing::error!(
                    tmp = %sm.tmp_abs.display(),
                    src = %sm.src_abs.display(),
                    "Skipped restoring sidecar temp file because source path already exists (temp file preserved)"
                );
            } else if let Err(rb_err) = atomic_move_noreplace_with_group_fallback(
                &sm.tmp_abs,
                &sm.src_abs,
                None,
                None,
            ) {
                tracing::error!(
                    tmp = %sm.tmp_abs.display(),
                    src = %sm.src_abs.display(),
                    error = %rb_err,
                    "Failed restoring sidecar temp file during organize"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollback_two_phase_never_overwrites_unvacated_destination() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("A.mkv");
        let tmp_rb = tmp.path().join(".marquee-rb-0");
        let dest = tmp.path().join("B.mkv");
        std::fs::write(&src, b"file-at-A").unwrap();
        std::fs::write(&dest, b"surviving-file-at-B").unwrap();

        let mv = PlannedOrganizeMove {
            media_file_id: 1,
            old_rel: "B.mkv".to_string(),
            new_rel: "A.mkv".to_string(),
            src_abs: src.clone(),
            tmp_abs: tmp_rb.clone(),
            dest_abs: dest.clone(),
            old_parent_str: tmp.path().to_string_lossy().into_owned(),
            dest_parent_str: tmp.path().to_string_lossy().into_owned(),
        };

        let failures = rollback_two_phase(&[mv]);
        assert_eq!(failures.len(), 1);
        assert!(failures[0].contains("not vacated"));
        assert_eq!(std::fs::read(&dest).unwrap(), b"surviving-file-at-B");
        assert_eq!(std::fs::read(&tmp_rb).unwrap(), b"file-at-A");
        assert!(!src.exists());
    }

    #[test]
    fn relocate_matching_sidecars_batch_moves_subs_and_subtitles_subdirs() {
        let tmp = tempfile::tempdir().unwrap();
        let subs_dir = tmp.path().join("Subs");
        let subtitles_dir = tmp.path().join("Subtitles");
        std::fs::create_dir_all(&subs_dir).unwrap();
        std::fs::create_dir_all(&subtitles_dir).unwrap();
        let old_video = tmp.path().join("OldMovie.mkv");
        let new_video = tmp.path().join("NewMovie.mkv");
        std::fs::write(&new_video, b"video").unwrap();
        std::fs::write(tmp.path().join("OldMovie.en.srt"), b"en").unwrap();
        std::fs::write(subs_dir.join("OldMovie.es.srt"), b"es").unwrap();
        std::fs::write(subtitles_dir.join("OldMovie.fr.srt"), b"fr").unwrap();
        std::fs::write(subs_dir.join("OtherMovie.de.srt"), b"de").unwrap();

        let mv = PlannedOrganizeMove {
            media_file_id: 1,
            old_rel: "OldMovie.mkv".to_string(),
            new_rel: "NewMovie.mkv".to_string(),
            src_abs: old_video,
            tmp_abs: tmp.path().join(".marquee-rb-0"),
            dest_abs: new_video,
            old_parent_str: tmp.path().to_string_lossy().into_owned(),
            dest_parent_str: tmp.path().to_string_lossy().into_owned(),
        };

        relocate_matching_sidecars_batch(
            tmp.path(),
            &[mv],
            &MediaManagementConfig::default(),
            None,
            None,
        );

        assert!(tmp.path().join("NewMovie.en.srt").exists());
        assert!(subs_dir.join("NewMovie.es.srt").exists());
        assert!(subtitles_dir.join("NewMovie.fr.srt").exists());
        assert!(subs_dir.join("OtherMovie.de.srt").exists());
        assert!(!subs_dir.join("OldMovie.es.srt").exists());
        assert!(!subtitles_dir.join("OldMovie.fr.srt").exists());
    }
}
