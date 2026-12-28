//! Filesystem transfer, backup staging, sidecar moves, and rollback primitives for relocation.
//!
//! Owns `transfer_target_files_on_disk`, `rollback_transferred_pairs`, `append_rollback_warning`,
//! `collect_matching_sidecars`, `paths_refer_to_same_file`, and noreplace/case-only rename guards.
//! Does *not* own DB state (`relocation::commit`) or post-commit cleanup (`relocation::cleanup`).
//! Invariant: confines all paths within root folders on blocking threads outside any DB TX.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use marquee_domain::parser::is_video_file;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::error::CoreError;
use crate::media_fs::{
    atomic_move_noreplace_with_group_fallback, atomic_move_noreplace_with_group_fallback_cancel,
    create_dir_all_with_perms_and_group, ensure_within_root, is_case_only_same_file,
    normalize_rel_path, resolve_chown_group, resolve_target_dir,
};

use super::MovePreflight;
use crate::targets::types::{MoveCollisionAction, MoveTargetRequest};

const SIDECAR_EXTENSIONS: &[&str] = &[
    "srt", "ass", "ssa", "sub", "idx", "vtt", "sup", "nfo", "jpg", "jpeg", "png", "webp",
];

pub(super) struct DiskTransferOutcome {
    pub(super) transferred_pairs: Vec<(PathBuf, PathBuf)>,
    /// Staged `.marquee-bak-*` backups of replaced-target files: `(bak_path, logical_orig_path, rep_root)`.
    pub(super) staged_backups: Vec<(PathBuf, PathBuf, PathBuf)>,
    pub(super) updated_rel_paths: Vec<(i64, String)>,
    pub(super) updated_standalone_folder_path: Option<String>,
    pub(super) files_moved: usize,
    pub(super) is_standalone: bool,
}

/// Returns `true` when `a` and `b` refer to the same directory entry — including exact path match,
/// canonical equality, case-only aliases on case-insensitive mounts (SMB/NTFS/exFAT/casefold),
/// and Linux bind mounts (same `(st_dev, st_ino)`, same parent `(st_dev, st_ino)`, and
/// case-insensitively equal leaf filename). Distinct hardlinks at different names return `false`.
pub(super) fn paths_refer_to_same_file(a: &Path, b: &Path) -> bool {
    if is_case_only_same_file(a, b) {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Some(na), Some(nb)) = (
            a.file_name().and_then(|n| n.to_str()),
            b.file_name().and_then(|n| n.to_str()),
        ) && na.to_lowercase() == nb.to_lowercase()
            && let (Some(pa), Some(pb)) = (a.parent(), b.parent())
            && let (Ok(ma), Ok(mb), Ok(mpa), Ok(mpb)) = (
                std::fs::symlink_metadata(a),
                std::fs::symlink_metadata(b),
                std::fs::metadata(pa),
                std::fs::metadata(pb),
            )
            && ma.dev() == mb.dev()
            && ma.ino() == mb.ino()
            && mpa.dev() == mpb.dev()
            && mpa.ino() == mpb.ino()
        {
            return true;
        }
    }
    false
}

/// Collects regular non-symlink sidecars matching `media_file`'s stem while excluding any sidecar
/// owned by a longer sibling video stem (e.g. `Dune.mkv` must never claim `Dune.Part.Two.en.srt`).
pub(super) fn collect_matching_sidecars(media_file: &Path) -> Vec<PathBuf> {
    let Some(parent) = media_file.parent() else {
        return Vec::new();
    };
    let Some(stem) = media_file.file_stem().and_then(|s| s.to_str()) else {
        return Vec::new();
    };
    let stem_lower = stem.to_ascii_lowercase();
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };

    let mut dir_files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path == media_file {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            continue;
        }
        dir_files.push(path);
    }

    let other_video_stems_lower: Vec<String> = dir_files
        .iter()
        .filter(|p| is_video_file(p))
        .filter_map(|p| p.file_stem().and_then(|s| s.to_str()))
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| s.len() > stem_lower.len() && s.starts_with(&stem_lower))
        .collect();

    let own_prefix = format!("{stem_lower}.");
    let mut out = Vec::new();
    for path in dir_files {
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !SIDECAR_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()) {
            continue;
        }
        let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let fname_lower = fname.to_ascii_lowercase();
        if !fname_lower.starts_with(&own_prefix) {
            continue;
        }
        if other_video_stems_lower
            .iter()
            .any(|other| fname_lower.starts_with(&format!("{other}.")))
        {
            continue;
        }
        out.push(path);
    }
    out
}

fn remap_sidecar_filename(sc_name: &str, old_stem: &str, new_stem: &str) -> String {
    if new_stem == old_stem {
        return sc_name.to_string();
    }
    if let Some(suffix) = sc_name.strip_prefix(old_stem) {
        return format!("{new_stem}{suffix}");
    }
    if sc_name.len() >= old_stem.len()
        && sc_name.is_char_boundary(old_stem.len())
        && sc_name[..old_stem.len()].eq_ignore_ascii_case(old_stem)
    {
        return format!("{new_stem}{}", &sc_name[old_stem.len()..]);
    }
    sc_name.to_string()
}

fn disambiguate_dest_file_path(dest: &Path, label: &str) -> PathBuf {
    let parent = dest.parent().unwrap_or_else(|| Path::new(""));
    let stem = dest
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("video");
    let ext = dest.extension().and_then(|e| e.to_str());
    let safe_label: String = label
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            _ => c,
        })
        .collect::<String>()
        .trim()
        .to_string();

    if !safe_label.is_empty() {
        let candidate_name = match ext {
            Some(e) => format!("{stem} [{safe_label}].{e}"),
            None => format!("{stem} [{safe_label}]"),
        };
        let candidate = parent.join(candidate_name);
        if std::fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
    }

    for n in 2..=999 {
        let candidate_name = match ext {
            Some(e) => format!("{stem} ({n}).{e}"),
            None => format!("{stem} ({n})"),
        };
        let candidate = parent.join(candidate_name);
        if std::fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
    }
    dest.to_path_buf()
}

pub(super) fn rollback_transferred_pairs(
    pairs: &[(PathBuf, PathBuf)],
    staged_backups: &[(PathBuf, PathBuf, PathBuf)],
) -> Vec<String> {
    let mut failures = Vec::new();
    for (src, dst) in pairs.iter().rev() {
        if std::fs::symlink_metadata(dst).is_err() {
            continue;
        }
        let can_restore =
            std::fs::symlink_metadata(src).is_err() || is_case_only_same_file(dst, src);
        if !can_restore {
            tracing::error!(
                source_path = %dst.display(),
                dest_path = %src.display(),
                "Failed rolling back moved file: original path is occupied; preserved destination"
            );
            failures.push(format!(
                "restore '{}' -> '{}': original path is occupied (destination preserved)",
                dst.display(),
                src.display()
            ));
            continue;
        }
        if let Err(e) = atomic_move_noreplace_with_group_fallback(dst, src, None, None) {
            tracing::error!(
                source_path = %dst.display(),
                dest_path = %src.display(),
                error = %e,
                "Failed rolling back moved file during target relocation"
            );
            failures.push(format!(
                "restore '{}' -> '{}': {e}",
                dst.display(),
                src.display()
            ));
        }
    }
    for (bak, orig, _) in staged_backups.iter().rev() {
        if std::fs::symlink_metadata(bak).is_err() {
            continue;
        }
        if std::fs::symlink_metadata(orig).is_ok() {
            tracing::error!(
                backup_path = %bak.display(),
                orig_path = %orig.display(),
                "Failed restoring staged backup: original path is still occupied; backup preserved"
            );
            failures.push(format!(
                "restore backup '{}' -> '{}': original path is still occupied (backup preserved)",
                bak.display(),
                orig.display()
            ));
            continue;
        }
        if let Err(e) = atomic_move_noreplace_with_group_fallback(bak, orig, None, None) {
            tracing::error!(
                source_path = %bak.display(),
                dest_path = %orig.display(),
                error = %e,
                "Failed restoring staged backup during target relocation rollback"
            );
            failures.push(format!(
                "restore backup '{}' -> '{}': {e}",
                bak.display(),
                orig.display()
            ));
        }
    }
    failures
}

pub(super) fn append_rollback_warning(err: CoreError, rollback_failures: &[String]) -> CoreError {
    if rollback_failures.is_empty() {
        return err;
    }
    let note = format!(
        " (WARNING: partial disk rollback failed for {} item(s): {}; manual inspection required)",
        rollback_failures.len(),
        rollback_failures.join("; ")
    );
    match err {
        CoreError::Conflict(msg) => CoreError::Conflict(format!("{msg}{note}")),
        CoreError::Validation { message, field } => CoreError::Validation {
            message: format!("{message}{note}"),
            field,
        },
        CoreError::NotFound(msg) => CoreError::NotFound(format!("{msg}{note}")),
        CoreError::Forbidden(msg) => CoreError::Forbidden(format!("{msg}{note}")),
        CoreError::BadRequest(msg) => CoreError::BadRequest(format!("{msg}{note}")),
        CoreError::Unauthorized(msg) => CoreError::Unauthorized(format!("{msg}{note}")),
        CoreError::TooManyRequests(msg) => CoreError::TooManyRequests(format!("{msg}{note}")),
        CoreError::External(msg) => CoreError::External(format!("{msg}{note}")),
        CoreError::Internal(inner) => CoreError::Internal(anyhow::anyhow!("{inner}{note}")),
    }
}

fn fail_with_rollback(
    err: CoreError,
    transferred_pairs: &[(PathBuf, PathBuf)],
    staged_backups: &[(PathBuf, PathBuf, PathBuf)],
) -> CoreError {
    let rb_fail = rollback_transferred_pairs(transferred_pairs, staged_backups);
    append_rollback_warning(err, &rb_fail)
}

enum StageBackupResult {
    /// Destination is owned by the replaced target and was safely renamed to `.marquee-bak-*`.
    Staged,
    /// Destination is not owned by the replaced target (must not be overwritten).
    NotOwned,
    /// Destination is owned by the replaced target, but renaming it to `.marquee-bak-*` failed.
    RenameFailed(std::io::Error),
}

/// If `dst_path` is a regular file owned by the replaced target, atomically rename it to a
/// sibling `.marquee-bak-*` path and push it onto `staged_backups` for rollback/post-commit cleanup.
fn try_stage_replaced_backup(
    dst_path: &Path,
    replaced_owned_canon: &HashSet<PathBuf>,
    replaced_owned_paths: &[PathBuf],
    replaced_root_path: Option<&PathBuf>,
    staged_backups: &mut Vec<(PathBuf, PathBuf, PathBuf)>,
) -> StageBackupResult {
    let is_regular = std::fs::symlink_metadata(dst_path)
        .ok()
        .is_some_and(|m| !m.file_type().is_symlink() && m.file_type().is_file());
    let is_owned = is_regular
        && (std::fs::canonicalize(dst_path)
            .ok()
            .is_some_and(|c| replaced_owned_canon.contains(&c))
            || replaced_owned_paths
                .iter()
                .any(|p| paths_refer_to_same_file(p, dst_path)));
    let (true, Some(rep_root), Some(parent)) = (is_owned, replaced_root_path, dst_path.parent())
    else {
        return StageBackupResult::NotOwned;
    };
    let bak = parent.join(format!(".marquee-bak-{}", Uuid::new_v4().simple()));
    match crate::media_fs::rename_noreplace(dst_path, &bak) {
        Ok(()) => {
            staged_backups.push((bak, dst_path.to_path_buf(), rep_root.clone()));
            StageBackupResult::Staged
        }
        Err(e) => StageBackupResult::RenameFailed(e),
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_collision_for_dest(
    dst_abs: &mut PathBuf,
    allow_filename_disambig: bool,
    dest_label: &str,
    dest_root: &Path,
    replaced_owned_canon: &HashSet<PathBuf>,
    replaced_owned_paths: &[PathBuf],
    replaced_root_path: Option<&PathBuf>,
    staged_backups: &mut Vec<(PathBuf, PathBuf, PathBuf)>,
) -> Result<(), CoreError> {
    if allow_filename_disambig {
        *dst_abs = disambiguate_dest_file_path(dst_abs, dest_label);
        ensure_within_root(dest_root, dst_abs)?;
    } else {
        match try_stage_replaced_backup(
            dst_abs,
            replaced_owned_canon,
            replaced_owned_paths,
            replaced_root_path,
            staged_backups,
        ) {
            StageBackupResult::Staged => {}
            StageBackupResult::RenameFailed(e) => {
                return Err(CoreError::Internal(anyhow::anyhow!(
                    "Failed staging backup of replaced file '{}': {e}",
                    dst_abs.display()
                )));
            }
            StageBackupResult::NotOwned => {
                return Err(CoreError::Conflict(format!(
                    "Destination file '{}' already exists on disk",
                    dst_abs.display()
                )));
            }
        }
    }
    if std::fs::symlink_metadata(&*dst_abs).is_ok() {
        return Err(CoreError::Conflict(format!(
            "Destination file '{}' already exists on disk",
            dst_abs.display()
        )));
    }
    Ok(())
}

pub(super) async fn transfer_target_files_on_disk(
    req: &MoveTargetRequest,
    plan: &MovePreflight,
    cancel: &CancellationToken,
) -> Result<DiskTransferOutcome, CoreError> {
    if !req.move_files || plan.owned_files.is_empty() || plan.old_target_dir == plan.dest_target_dir
    {
        let is_standalone = if !plan.owned_files.is_empty() {
            let p = plan.old_target_dir.clone();
            tokio::task::spawn_blocking(move || {
                std::fs::symlink_metadata(&p)
                    .map(|m| !m.file_type().is_symlink() && m.file_type().is_file())
                    .unwrap_or(false)
            })
            .await
            .unwrap_or(false)
        } else {
            false
        };
        return Ok(DiskTransferOutcome {
            transferred_pairs: Vec::new(),
            staged_backups: Vec::new(),
            updated_rel_paths: Vec::new(),
            updated_standalone_folder_path: None,
            files_moved: 0,
            is_standalone,
        });
    }

    let perms_owned = plan
        .cfg
        .set_permissions
        .then(|| (plan.cfg.chmod_folder.clone(), plan.cfg.chmod_file.clone()));
    let chown_group_owned = resolve_chown_group(&plan.cfg).map(str::to_string);
    let folder_mode = plan
        .cfg
        .set_permissions
        .then(|| plan.cfg.chmod_folder.clone());
    let allow_filename_disambig = matches!(req.collision_action, MoveCollisionAction::KeepBoth);

    let files_to_move: Vec<(i64, String)> = plan
        .owned_files
        .iter()
        .map(|f| (f.id, f.relative_path.clone()))
        .collect();
    let replaced_spec: Option<(PathBuf, String, Vec<String>)> =
        plan.replaced_target.as_ref().map(|rep| {
            (
                PathBuf::from(&rep.root_folder.path),
                rep.target.folder_path.clone(),
                rep.files.iter().map(|f| f.relative_path.clone()).collect(),
            )
        });
    let old_root = plan.old_root_path.clone();
    let dest_root = plan.dest_root_path.clone();
    let old_dir = plan.old_target_dir.clone();
    let dest_dir = plan.dest_target_dir.clone();
    let dest_folder_path_was_abs = Path::new(&plan.dest_folder_path).is_absolute();
    let dest_label = plan.dest_label.clone();
    let cancel_c = cancel.clone();

    tokio::task::spawn_blocking(move || {
        let mut transferred_pairs: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut staged_backups: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::new();
        let mut updated_rel_paths: Vec<(i64, String)> = Vec::new();
        let mut updated_standalone_folder_path: Option<String> = None;
        let mut files_moved: usize = 0;

        // Collect canonical and raw paths owned by the replaced target (and its regular sidecars)
        // so ReplaceExisting can stage reversible `.marquee-bak-*` backups on POSIX,
        // case-insensitive, and bind-mounted roots without ever overwriting untracked files.
        let mut replaced_owned_canon: HashSet<PathBuf> = HashSet::new();
        let mut replaced_owned_paths: Vec<PathBuf> = Vec::new();
        let mut replaced_root_path: Option<PathBuf> = None;
        if let Some((rep_root, rep_folder_path, rep_rel_paths)) = replaced_spec {
            if let Ok(rep_dir) = resolve_target_dir(&rep_root, &rep_folder_path) {
                let rep_standalone = std::fs::symlink_metadata(&rep_dir)
                    .map(|m| !m.file_type().is_symlink() && m.file_type().is_file())
                    .unwrap_or(false);
                for rel in rep_rel_paths {
                    let abs = if rep_standalone {
                        rep_dir.clone()
                    } else {
                        rep_dir.join(&rel)
                    };
                    if let Ok(checked) = ensure_within_root(&rep_root, &abs)
                        && let Ok(meta) = std::fs::symlink_metadata(&checked)
                        && !meta.file_type().is_symlink()
                        && meta.file_type().is_file()
                    {
                        for sc in collect_matching_sidecars(&checked) {
                            if let Ok(safe_sc) = ensure_within_root(&rep_root, &sc) {
                                if let Ok(sc_c) = std::fs::canonicalize(&safe_sc) {
                                    replaced_owned_canon.insert(sc_c);
                                }
                                replaced_owned_paths.push(safe_sc);
                            }
                        }
                        if let Ok(c) = std::fs::canonicalize(&checked) {
                            replaced_owned_canon.insert(c);
                        }
                        replaced_owned_paths.push(checked);
                    }
                }
            }
            replaced_root_path = Some(rep_root);
        }

        let perms_ref = perms_owned
            .as_ref()
            .map(|(d, f)| (d.as_str(), f.as_str()));
        let chown_group_ref = chown_group_owned.as_deref();

        let is_standalone = std::fs::symlink_metadata(&old_dir)
            .map(|m| !m.file_type().is_symlink() && m.file_type().is_file())
            .unwrap_or(false);
        if !is_standalone {
            create_dir_all_with_perms_and_group(&dest_dir, folder_mode.as_deref(), chown_group_ref)?;
        } else if let Some(parent) = dest_dir.parent() {
            create_dir_all_with_perms_and_group(parent, folder_mode.as_deref(), chown_group_ref)?;
        }

        for (file_id, rel_path) in files_to_move {
            if cancel_c.is_cancelled() {
                return Err(fail_with_rollback(
                    CoreError::Conflict("Target move cancelled".to_string()),
                    &transferred_pairs,
                    &staged_backups,
                ));
            }

            let src_abs = if is_standalone {
                old_dir.clone()
            } else {
                old_dir.join(&rel_path)
            };
            let src_meta = match std::fs::symlink_metadata(&src_abs) {
                Ok(m) => m,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => {
                    return Err(fail_with_rollback(
                        CoreError::Internal(anyhow::anyhow!(
                            "Failed inspecting source '{}': {e}",
                            src_abs.display()
                        )),
                        &transferred_pairs,
                        &staged_backups,
                    ));
                }
            };
            if src_meta.file_type().is_symlink() || !src_meta.file_type().is_file() {
                return Err(fail_with_rollback(
                    CoreError::validation(
                        format!(
                            "Refusing to move non-regular or symlink source path '{}'",
                            src_abs.display()
                        ),
                        Some("folder_path"),
                    ),
                    &transferred_pairs,
                    &staged_backups,
                ));
            }
            if let Err(e) = ensure_within_root(&old_root, &src_abs) {
                return Err(fail_with_rollback(e, &transferred_pairs, &staged_backups));
            }

            let mut dst_abs = if is_standalone {
                dest_dir.clone()
            } else {
                dest_dir.join(&rel_path)
            };
            // Always verify root containment before inspecting, disambiguating, or staging
            // backups at `dst_abs` so a symlinked intermediate dir can never be traversed.
            if let Err(e) = ensure_within_root(&dest_root, &dst_abs) {
                return Err(fail_with_rollback(e, &transferred_pairs, &staged_backups));
            }

            let same_file = is_case_only_same_file(&src_abs, &dst_abs);
            if !same_file
                && std::fs::symlink_metadata(&dst_abs).is_ok()
                && let Err(e) = resolve_collision_for_dest(
                    &mut dst_abs,
                    allow_filename_disambig,
                    &dest_label,
                    &dest_root,
                    &replaced_owned_canon,
                    &replaced_owned_paths,
                    replaced_root_path.as_ref(),
                    &mut staged_backups,
                )
            {
                return Err(fail_with_rollback(e, &transferred_pairs, &staged_backups));
            }

            let sidecars = collect_matching_sidecars(&src_abs);

            if let Some(parent) = dst_abs.parent()
                && let Err(e) = create_dir_all_with_perms_and_group(
                    parent,
                    folder_mode.as_deref(),
                    chown_group_ref,
                )
            {
                return Err(fail_with_rollback(e, &transferred_pairs, &staged_backups));
            }

            // Always use noreplace so case-sensitive distinct hardlinks at case-differing paths
            // never clobber `dst_abs` or destroy it during rollback.
            let move_res = match atomic_move_noreplace_with_group_fallback_cancel(
                &src_abs,
                &dst_abs,
                perms_ref,
                chown_group_ref,
                Some(&cancel_c),
            ) {
                Ok(res) => Ok(res),
                Err(CoreError::Conflict(_)) if same_file && !cancel_c.is_cancelled() => {
                    if let Err(e) = resolve_collision_for_dest(
                        &mut dst_abs,
                        allow_filename_disambig,
                        &dest_label,
                        &dest_root,
                        &replaced_owned_canon,
                        &replaced_owned_paths,
                        replaced_root_path.as_ref(),
                        &mut staged_backups,
                    ) {
                        return Err(fail_with_rollback(e, &transferred_pairs, &staged_backups));
                    }
                    if let Some(parent) = dst_abs.parent()
                        && let Err(e) = create_dir_all_with_perms_and_group(
                            parent,
                            folder_mode.as_deref(),
                            chown_group_ref,
                        )
                    {
                        return Err(fail_with_rollback(e, &transferred_pairs, &staged_backups));
                    }
                    atomic_move_noreplace_with_group_fallback_cancel(
                        &src_abs,
                        &dst_abs,
                        perms_ref,
                        chown_group_ref,
                        Some(&cancel_c),
                    )
                }
                Err(e) => Err(e),
            };
            let (_, actual_dst) = match move_res {
                Ok(res) => res,
                Err(e) => return Err(fail_with_rollback(e, &transferred_pairs, &staged_backups)),
            };
            dst_abs = actual_dst;
            transferred_pairs.push((src_abs.clone(), dst_abs.clone()));
            files_moved += 1;

            // Move matching regular non-symlink sidecars next to the moved media file.
            let old_stem = src_abs.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            let new_stem = dst_abs.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            let dst_parent = dst_abs.parent().unwrap_or(&dest_dir);
            for sc in sidecars {
                if cancel_c.is_cancelled() {
                    return Err(fail_with_rollback(
                        CoreError::Conflict("Target move cancelled".to_string()),
                        &transferred_pairs,
                        &staged_backups,
                    ));
                }
                if ensure_within_root(&old_root, &sc).is_err() {
                    continue;
                }
                let Some(sc_name) = sc.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let sc_dst = dst_parent.join(remap_sidecar_filename(sc_name, old_stem, new_stem));
                if ensure_within_root(&dest_root, &sc_dst).is_err() {
                    continue;
                }
                let sc_same = is_case_only_same_file(&sc, &sc_dst);
                let mut sc_staged_bak = false;
                if !sc_same && std::fs::symlink_metadata(&sc_dst).is_ok() {
                    // Stage backup if owned by the replaced target; otherwise never overwrite
                    // an unrelated existing sidecar.
                    match try_stage_replaced_backup(
                        &sc_dst,
                        &replaced_owned_canon,
                        &replaced_owned_paths,
                        replaced_root_path.as_ref(),
                        &mut staged_backups,
                    ) {
                        StageBackupResult::Staged => sc_staged_bak = true,
                        StageBackupResult::NotOwned => continue,
                        StageBackupResult::RenameFailed(e) => {
                            tracing::warn!(
                                source = %sc.display(),
                                dest = %sc_dst.display(),
                                error = %e,
                                "Failed staging backup for replaced sidecar during relocation"
                            );
                            continue;
                        }
                    }
                }
                let sc_move_res = match atomic_move_noreplace_with_group_fallback_cancel(
                    &sc,
                    &sc_dst,
                    perms_ref,
                    chown_group_ref,
                    Some(&cancel_c),
                ) {
                    Ok(res) => Ok(res),
                    Err(CoreError::Conflict(_)) if sc_same && !cancel_c.is_cancelled() => {
                        match try_stage_replaced_backup(
                            &sc_dst,
                            &replaced_owned_canon,
                            &replaced_owned_paths,
                            replaced_root_path.as_ref(),
                            &mut staged_backups,
                        ) {
                            StageBackupResult::Staged => {
                                sc_staged_bak = true;
                                atomic_move_noreplace_with_group_fallback_cancel(
                                    &sc,
                                    &sc_dst,
                                    perms_ref,
                                    chown_group_ref,
                                    Some(&cancel_c),
                                )
                            }
                            StageBackupResult::NotOwned => continue,
                            StageBackupResult::RenameFailed(e) => {
                                tracing::warn!(
                                    source = %sc.display(),
                                    dest = %sc_dst.display(),
                                    error = %e,
                                    "Failed staging backup for replaced sidecar during relocation"
                                );
                                continue;
                            }
                        }
                    }
                    Err(e) => Err(e),
                };
                match sc_move_res {
                    Ok((_, actual_sc_dst)) => transferred_pairs.push((sc, actual_sc_dst)),
                    Err(e) => {
                        // Never leave a just-staged replaced sidecar backup orphaned on retry failure.
                        if sc_staged_bak
                            && let Some((bak, orig, rep_root)) = staged_backups.pop()
                            && let Err(restore_err) =
                                atomic_move_noreplace_with_group_fallback(&bak, &orig, None, None)
                        {
                            tracing::error!(
                                backup = %bak.display(),
                                orig = %orig.display(),
                                error = %restore_err,
                                "Failed restoring replaced sidecar backup after sidecar move error"
                            );
                            staged_backups.push((bak, orig, rep_root));
                        }
                        if cancel_c.is_cancelled() {
                            return Err(fail_with_rollback(
                                CoreError::Conflict("Target move cancelled".to_string()),
                                &transferred_pairs,
                                &staged_backups,
                            ));
                        }
                        tracing::warn!(
                            source = %sc.display(),
                            dest = %sc_dst.display(),
                            error = %e,
                            "Failed moving sidecar during target relocation"
                        );
                    }
                }
            }

            if is_standalone {
                if dst_abs != dest_dir {
                    let dest_root_canon =
                        std::fs::canonicalize(&dest_root).unwrap_or_else(|_| dest_root.clone());
                    let new_folder = if dest_folder_path_was_abs {
                        Some(dst_abs.to_string_lossy().to_string())
                    } else {
                        dst_abs
                            .strip_prefix(&dest_root)
                            .or_else(|_| dst_abs.strip_prefix(&dest_root_canon))
                            .ok()
                            .and_then(|p| normalize_rel_path(p).ok())
                    };
                    if let Some(nf) = new_folder {
                        updated_standalone_folder_path = Some(nf);
                    }
                }
                if let Some(leaf) = dst_abs.file_name().and_then(|n| n.to_str())
                    && leaf != rel_path
                {
                    updated_rel_paths.push((file_id, leaf.to_string()));
                }
            } else if let Ok(new_rel) = dst_abs.strip_prefix(&dest_dir)
                && let Ok(norm) = normalize_rel_path(new_rel)
                && norm != rel_path
            {
                updated_rel_paths.push((file_id, norm));
            }
        }

        Ok(DiskTransferOutcome {
            transferred_pairs,
            staged_backups,
            updated_rel_paths,
            updated_standalone_folder_path,
            files_moved,
            is_standalone,
        })
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("move_target transfer panicked: {e}")))?
}
