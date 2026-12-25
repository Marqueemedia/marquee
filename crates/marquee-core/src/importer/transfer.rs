//! Blocking disk transfer, sidecar handling, collision resolution, and rollback for imports.
//!
//! Owns `prepare_and_transfer_import`, destination de-collision, sidecar/extra-file copying, and
//! rollback on DB commit failure. Does *not* own DB commits (`importer::import_flow`) or primitive
//! atomic moves (`media_fs::transfer`).
//! Invariants: runs inside `spawn_blocking` outside DB write TXs; checks free space and root confinement before moving files.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use marquee_domain::hygiene::{CompiledHygienePolicy, HygieneVerdict};
use marquee_domain::naming::MediaManagementConfig;
use uuid::Uuid;

use crate::error::CoreError;
use crate::media_fs::{
    TransferMode, TransferOutcome, atomic_transfer_file, atomic_transfer_file_with_group_fallback,
    check_minimum_free_space, ensure_within_root, move_to_recycle_bin, move_to_recycle_bin_as,
    normalize_rel_path, prune_empty_dirs_up_to, resolve_target_base_dir,
};

pub(super) struct TransferredExtra {
    pub(super) src_abs: PathBuf,
    pub(super) dest_abs: PathBuf,
    pub(super) outcome: TransferOutcome,
    pub(super) overwritten_backup: Option<(PathBuf, PathBuf)>,
}

pub(super) struct DiskTransferResult {
    pub(super) outcome: TransferOutcome,
    pub(super) actual_dest_abs: PathBuf,
    pub(super) extra_rel_paths: Vec<String>,
    pub(super) extras: Vec<TransferredExtra>,
    pub(super) same_path_backup: Option<(PathBuf, PathBuf)>,
}

pub(super) struct PreparedImportTransfer {
    pub(super) dest_abs: PathBuf,
    pub(super) final_rel_path: String,
    pub(super) updated_standalone_folder_path: Option<String>,
    pub(super) replaced_abs_paths: Vec<PathBuf>,
    pub(super) other_superseded_ids: Vec<i64>,
    pub(super) replaced_rel_paths: Vec<String>,
    pub(super) superseded_ids: Vec<i64>,
    pub(super) disk_transfer: DiskTransferResult,
}

pub(super) struct PrepareTransferInput {
    pub(super) root_path: PathBuf,
    pub(super) old_root_path: PathBuf,
    pub(super) old_folder_rel: String,
    pub(super) target_folder_rel: String,
    pub(super) proposed_rel: String,
    pub(super) source_path: PathBuf,
    pub(super) size_bytes: i64,
    pub(super) transfer_mode: TransferMode,
    pub(super) superseded_entries: Vec<(i64, String)>,
    pub(super) cfg: MediaManagementConfig,
    pub(super) compiled_hygiene: CompiledHygienePolicy,
}

fn is_same_file_identity(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    if let (Ok(ca), Ok(cb)) = (std::fs::canonicalize(a), std::fs::canonicalize(b))
        && ca == cb
    {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(ma), Ok(mb)) = (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b))
            && ma.dev() == mb.dev()
            && ma.ino() == mb.ino()
        {
            return true;
        }
    }
    false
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

fn is_cross_device_transfer(src: &Path, dest_dir: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let Some(src_dev) = std::fs::metadata(src).ok().map(|m| m.dev()) else {
            return false;
        };
        let mut cur = dest_dir.to_path_buf();
        while !cur.exists() {
            if !cur.pop() {
                return false;
            }
        }
        let Some(dest_dev) = std::fs::metadata(&cur).ok().map(|m| m.dev()) else {
            return false;
        };
        src_dev != dest_dev
    }
    #[cfg(not(unix))]
    {
        let _ = (src, dest_dir);
        false
    }
}

fn required_extra_space_bytes(mode: TransferMode, src_size: i64, cross_device: bool) -> u64 {
    let needs_dest_space = match mode {
        TransferMode::Copy => true,
        TransferMode::HardlinkOrCopy | TransferMode::Move => cross_device,
    };
    if needs_dest_space {
        u64::try_from(src_size).unwrap_or(0)
    } else {
        0
    }
}

pub(super) async fn prepare_and_transfer_import(
    input: PrepareTransferInput,
) -> Result<PreparedImportTransfer, CoreError> {
    tokio::task::spawn_blocking(move || {
        let (target_dir, is_standalone_file) =
            resolve_target_base_dir(&input.root_path, &input.target_folder_rel)?;
        let (old_target_dir, _) =
            resolve_target_base_dir(&input.old_root_path, &input.old_folder_rel)?;
        let cross_device = is_cross_device_transfer(&input.source_path, &target_dir);
        let extra_space_bytes =
            required_extra_space_bytes(input.transfer_mode, input.size_bytes, cross_device);
        check_minimum_free_space(
            &target_dir,
            input.cfg.minimum_free_space_mb,
            extra_space_bytes,
        )?;

        let mut superseded_paths_abs: HashSet<PathBuf> = HashSet::new();
        let mut replaced_abs_paths: Vec<PathBuf> = Vec::new();
        let mut other_superseded_ids: Vec<i64> = Vec::new();
        let mut replaced_rel_paths: Vec<String> = Vec::new();
        let mut superseded_ids: Vec<i64> = Vec::new();

        for (fid, rel) in input.superseded_entries {
            superseded_ids.push(fid);
            if let Ok(abs) = ensure_within_root(&input.old_root_path, &old_target_dir.join(&rel)) {
                let is_same_as_source = is_same_file_identity(&input.source_path, &abs);
                if !is_same_as_source {
                    other_superseded_ids.push(fid);
                    replaced_rel_paths.push(rel);
                }
                superseded_paths_abs.insert(abs.clone());
                replaced_abs_paths.push(abs);
            } else {
                other_superseded_ids.push(fid);
                replaced_rel_paths.push(rel);
            }
        }

        let (dest_abs, mut final_rel_path) = resolve_non_colliding_destination(
            &input.root_path,
            &target_dir,
            &input.proposed_rel,
            &input.source_path,
            &superseded_paths_abs,
        )?;

        let disk_transfer = transfer_primary_and_sidecars(
            &input.root_path,
            &input.source_path,
            &dest_abs,
            &target_dir,
            input.transfer_mode,
            &input.cfg,
            &input.compiled_hygiene,
            &superseded_paths_abs,
        )?;

        let final_dest_abs = disk_transfer.actual_dest_abs.clone();
        if final_dest_abs != dest_abs {
            let target_dir_canon =
                std::fs::canonicalize(&target_dir).unwrap_or_else(|_| target_dir.clone());
            if let Ok(rel) = final_dest_abs
                .strip_prefix(&target_dir_canon)
                .or_else(|_| final_dest_abs.strip_prefix(&target_dir))
                && let Ok(norm) = normalize_rel_path(rel)
            {
                final_rel_path = norm;
            }
        }

        let updated_standalone_folder_path = if is_standalone_file {
            let root_canon =
                std::fs::canonicalize(&input.root_path).unwrap_or_else(|_| input.root_path.clone());
            final_dest_abs
                .strip_prefix(&root_canon)
                .ok()
                .and_then(|p| normalize_rel_path(p).ok())
        } else {
            None
        };

        Ok::<_, CoreError>(PreparedImportTransfer {
            dest_abs: final_dest_abs,
            final_rel_path,
            updated_standalone_folder_path,
            replaced_abs_paths,
            other_superseded_ids,
            replaced_rel_paths,
            superseded_ids,
            disk_transfer,
        })
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("Disk transfer task panicked: {e}")))?
}

fn rollback_disk_transfer_sync(
    source_path: &Path,
    dest_abs: &Path,
    disk_transfer: DiskTransferResult,
) -> Vec<String> {
    let mut failures = Vec::new();
    for extra in disk_transfer.extras.into_iter().rev() {
        match extra.outcome {
            TransferOutcome::Moved => {
                if let Err(e) =
                    atomic_transfer_file(&extra.dest_abs, &extra.src_abs, TransferMode::Move, None)
                {
                    tracing::error!(
                        source_path = %extra.dest_abs.display(),
                        dest_path = %extra.src_abs.display(),
                        error = %e,
                        "Failed rolling back moved extra sidecar file"
                    );
                    failures.push(format!(
                        "restore sidecar '{}' -> '{}': {e}",
                        extra.dest_abs.display(),
                        extra.src_abs.display()
                    ));
                }
            }
            TransferOutcome::Copied | TransferOutcome::Reflinked | TransferOutcome::Hardlinked => {
                if let Err(e) = std::fs::remove_file(&extra.dest_abs)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    tracing::error!(
                        source_path = %extra.src_abs.display(),
                        dest_path = %extra.dest_abs.display(),
                        error = %e,
                        "Failed removing copied/hardlinked extra sidecar during rollback"
                    );
                    failures.push(format!(
                        "remove sidecar '{}': {e}",
                        extra.dest_abs.display()
                    ));
                }
            }
            TransferOutcome::AlreadyInPlace => {}
        }
        if let Some((bak, orig)) = extra.overwritten_backup
            && bak.exists()
            && let Err(e) = atomic_transfer_file(&bak, &orig, TransferMode::Move, None)
        {
            tracing::error!(
                source_path = %bak.display(),
                dest_path = %orig.display(),
                error = %e,
                "Failed restoring overwritten sidecar backup during rollback"
            );
            failures.push(format!(
                "restore sidecar backup '{}' -> '{}': {e}",
                bak.display(),
                orig.display()
            ));
        }
    }
    match disk_transfer.outcome {
        TransferOutcome::Moved => {
            if let Err(e) = atomic_transfer_file(dest_abs, source_path, TransferMode::Move, None) {
                tracing::error!(
                    source_path = %dest_abs.display(),
                    dest_path = %source_path.display(),
                    error = %e,
                    "Failed rolling back moved primary media file"
                );
                failures.push(format!(
                    "restore primary '{}' -> '{}': {e}",
                    dest_abs.display(),
                    source_path.display()
                ));
            }
        }
        TransferOutcome::Copied | TransferOutcome::Reflinked | TransferOutcome::Hardlinked => {
            if let Err(e) = std::fs::remove_file(dest_abs)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                tracing::error!(
                    source_path = %source_path.display(),
                    dest_path = %dest_abs.display(),
                    error = %e,
                    "Failed removing copied/hardlinked primary media file during rollback"
                );
                failures.push(format!("remove primary '{}': {e}", dest_abs.display()));
            }
        }
        TransferOutcome::AlreadyInPlace => {}
    }
    if let Some((bak, orig)) = disk_transfer.same_path_backup
        && bak.exists()
        && let Err(e) = atomic_transfer_file(&bak, &orig, TransferMode::Move, None)
    {
        tracing::error!(
            source_path = %bak.display(),
            dest_path = %orig.display(),
            error = %e,
            "Failed restoring overwritten primary backup during rollback"
        );
        failures.push(format!(
            "restore primary backup '{}' -> '{}': {e}",
            bak.display(),
            orig.display()
        ));
    }
    failures
}

pub(super) async fn rollback_disk_transfer(
    source_path: PathBuf,
    dest_abs: PathBuf,
    disk_transfer: DiskTransferResult,
) -> Vec<String> {
    match tokio::task::spawn_blocking(move || {
        rollback_disk_transfer_sync(&source_path, &dest_abs, disk_transfer)
    })
    .await
    {
        Ok(failures) => {
            if !failures.is_empty() {
                tracing::error!(
                    failure_count = failures.len(),
                    details = %failures.join("; "),
                    "Import disk rollback completed with partial failures; manual inspection required"
                );
            }
            failures
        }
        Err(join_err) => {
            tracing::error!(
                error = %join_err,
                "Import disk rollback task panicked"
            );
            vec![format!("rollback task panicked: {join_err}")]
        }
    }
}

pub(super) struct RetireFilesInput {
    pub(super) cfg: MediaManagementConfig,
    pub(super) root_path: PathBuf,
    pub(super) old_root_path: PathBuf,
    pub(super) dest_abs: PathBuf,
    pub(super) same_path_backup: Option<(PathBuf, PathBuf)>,
    pub(super) extra_backups: Vec<(PathBuf, PathBuf)>,
    pub(super) replaced_abs_paths: Vec<PathBuf>,
    pub(super) reloc_replace_files: Vec<(PathBuf, PathBuf)>,
}

/// Retires overwritten backups, superseded files, and replaced sibling files
/// strictly after the database transaction has committed.
pub(super) async fn retire_import_files(input: RetireFilesInput) -> Vec<PathBuf> {
    tokio::task::spawn_blocking(move || {
        let mut recycled = Vec::new();
        let recycle_bin = input.cfg.recycle_bin_path.as_deref().map(PathBuf::from);
        let same_path_backup_orig = input
            .same_path_backup
            .as_ref()
            .map(|(_, orig)| orig.clone());

        for (bak_path, orig_path) in input
            .same_path_backup
            .into_iter()
            .chain(input.extra_backups)
        {
            if !bak_path.exists() {
                continue;
            }
            if let Some(ref bin) = recycle_bin {
                match move_to_recycle_bin_as(&bak_path, &orig_path, &input.root_path, bin) {
                    Ok(rec_path) => recycled.push(rec_path),
                    Err(e) => tracing::warn!(
                        error = %e,
                        backup_path = %bak_path.display(),
                        "Failed moving overwritten backup file to recycle bin"
                    ),
                }
            } else if let Err(e) = std::fs::remove_file(&bak_path) {
                tracing::warn!(
                    error = %e,
                    backup_path = %bak_path.display(),
                    "Failed removing temporary overwritten backup file"
                );
            }
        }

        let retire_targets = input
            .replaced_abs_paths
            .into_iter()
            .map(|p| (p, input.old_root_path.clone(), "superseded"))
            .chain(
                input
                    .reloc_replace_files
                    .into_iter()
                    .map(|(p, r)| (p, r, "replaced sibling")),
            );

        for (old_path, old_root, label) in retire_targets {
            if is_same_file_identity(&old_path, &input.dest_abs) {
                continue;
            }
            if same_path_backup_orig
                .as_ref()
                .is_some_and(|orig| is_same_file_identity(&old_path, orig))
            {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(&old_path) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                tracing::warn!(
                    old_path = %old_path.display(),
                    kind = label,
                    "Refusing to retire non-regular or symlink path"
                );
                continue;
            }
            let safe_old = match ensure_within_root(&old_root, &old_path) {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        old_path = %old_path.display(),
                        kind = label,
                        "Refusing to retire path outside root folder"
                    );
                    continue;
                }
            };
            if is_same_file_identity(&safe_old, &input.dest_abs) {
                continue;
            }
            if let Some(ref bin) = recycle_bin {
                match move_to_recycle_bin(&safe_old, &old_root, bin) {
                    Ok(rec_path) => recycled.push(rec_path),
                    Err(e) => tracing::warn!(
                        error = %e,
                        old_path = %safe_old.display(),
                        kind = label,
                        "Failed moving retired file to recycle bin"
                    ),
                }
            } else if let Err(e) = std::fs::remove_file(&safe_old) {
                tracing::warn!(
                    error = %e,
                    old_path = %safe_old.display(),
                    kind = label,
                    "Failed deleting retired file"
                );
            }
            if input.cfg.delete_empty_folders
                && let Some(parent) = safe_old.parent()
            {
                prune_empty_dirs_up_to(parent, &old_root);
            }
        }

        recycled
    })
    .await
    .unwrap_or_default()
}

#[allow(clippy::too_many_arguments)]
fn transfer_primary_and_sidecars(
    root_path: &Path,
    source_path: &Path,
    dest_abs: &Path,
    target_dir: &Path,
    mode: TransferMode,
    cfg: &MediaManagementConfig,
    hygiene: &CompiledHygienePolicy,
    superseded_paths: &HashSet<PathBuf>,
) -> Result<DiskTransferResult, CoreError> {
    let perms = cfg
        .set_permissions
        .then_some((cfg.chmod_folder.as_str(), cfg.chmod_file.as_str()));
    let chown_group = cfg
        .set_permissions
        .then_some(cfg.chown_group.as_deref())
        .flatten();

    let is_same_file_in_place = is_same_file_identity(source_path, dest_abs);

    let mut same_path_backup: Option<(PathBuf, PathBuf)> = None;
    if !is_same_file_in_place
        && std::fs::symlink_metadata(dest_abs).is_ok()
        && superseded_paths
            .iter()
            .any(|sp| is_same_file_identity(sp, dest_abs))
        && let Some(parent) = dest_abs.parent()
    {
        let bak = parent.join(format!(".marquee-bak-{}", Uuid::new_v4().simple()));
        crate::media_fs::rename_noreplace(dest_abs, &bak).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed staging backup of superseded file '{}': {e}",
                dest_abs.display()
            ))
        })?;
        same_path_backup = Some((bak, dest_abs.to_path_buf()));
    }

    let (outcome, actual_dest_abs) =
        match atomic_transfer_file_with_group_fallback(source_path, dest_abs, mode, perms, chown_group) {
            Ok(pair) => pair,
            Err(err) => {
                let mut rollback_failures = Vec::new();
                if let Some((bak, orig)) = &same_path_backup
                    && bak.exists()
                    && let Err(rb_err) = atomic_transfer_file(bak, orig, TransferMode::Move, None)
                {
                    tracing::error!(
                        source_path = %bak.display(),
                        dest_path = %orig.display(),
                        error = %rb_err,
                        "Failed restoring primary backup after import transfer failure"
                    );
                    rollback_failures.push(format!(
                        "restore backup '{}' -> '{}': {rb_err}",
                        bak.display(),
                        orig.display()
                    ));
                }
                return Err(append_rollback_warning(err, &rollback_failures));
            }
        };

    let mut extra_rel_paths = Vec::new();
    let mut extras = Vec::new();
    if cfg.import_extra_files
        && outcome != TransferOutcome::AlreadyInPlace
        && !cfg.extra_file_extensions.is_empty()
        && let (Some(src_dir), Some(src_stem), Some(dest_dir), Some(dest_stem)) = (
            source_path.parent(),
            source_path.file_stem().and_then(|s| s.to_str()),
            actual_dest_abs.parent(),
            actual_dest_abs.file_stem().and_then(|s| s.to_str()),
        )
    {
        let prefix = format!("{src_stem}.");
        let prefix_lower = prefix.to_ascii_lowercase();
        let allowed_exts: HashSet<String> = cfg
            .extra_file_extensions
            .iter()
            .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|e| !e.is_empty())
            .collect();

        let dest_dir_canon = ensure_within_root(root_path, dest_dir)?;
        let target_dir_canon = ensure_within_root(root_path, target_dir)?;

        if let Ok(entries) = std::fs::read_dir(src_dir) {
            let dir_entries: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                .filter(|e| e.file_type().is_ok_and(|ft| !ft.is_symlink() && ft.is_file()))
                .map(|e| e.path())
                .collect();
            let own_stem_lower = src_stem.to_ascii_lowercase();
            let other_video_stems_lower: Vec<String> = dir_entries
                .iter()
                .filter(|p| p.as_path() != source_path)
                .filter(|p| marquee_domain::parser::is_video_file(p))
                .filter_map(|p| p.file_stem().and_then(|s| s.to_str()))
                .map(|s| s.to_ascii_lowercase())
                .filter(|s| s.len() > own_stem_lower.len() && s.starts_with(&own_stem_lower))
                .collect();
            let mut used_sidecar_names: HashSet<String> = HashSet::new();

            for extra_src in dir_entries {
                if extra_src == source_path {
                    continue;
                }
                let Some(name) = extra_src.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let name_lower = name.to_ascii_lowercase();
                if !name_lower.starts_with(&prefix_lower) {
                    continue;
                }
                if sidecar_belongs_to_sibling_video(
                    &name_lower,
                    &own_stem_lower,
                    &other_video_stems_lower,
                ) {
                    continue;
                }
                let Some(ext) = extra_src.extension().and_then(|e| e.to_str()) else {
                    continue;
                };
                if !allowed_exts.contains(&ext.to_ascii_lowercase()) {
                    continue;
                }
                let src_str_lossy = source_path.to_string_lossy();
                let extra_src_str = extra_src.to_string_lossy();
                if matches!(
                    hygiene.inspect(&[src_str_lossy.as_ref(), extra_src_str.as_ref()]),
                    HygieneVerdict::Blocked { .. }
                ) {
                    continue;
                }

                let suffix = &name[prefix.len()..];
                let mut dest_extra_name = sanitize_and_cap_sidecar_name(dest_stem, suffix);
                if !used_sidecar_names.insert(dest_extra_name.to_ascii_lowercase()) {
                    for n in 2..=99 {
                        let tagged = format!("{n}.{suffix}");
                        let alt = sanitize_and_cap_sidecar_name(dest_stem, &tagged);
                        if used_sidecar_names.insert(alt.to_ascii_lowercase()) {
                            dest_extra_name = alt;
                            break;
                        }
                    }
                }
                let Ok(_) = ensure_within_root(root_path, &dest_dir_canon.join(&dest_extra_name))
                else {
                    continue;
                };
                let dest_extra = dest_dir_canon.join(&dest_extra_name);

                let mut overwritten_backup = None;
                if let Ok(existing_meta) = std::fs::symlink_metadata(&dest_extra) {
                    if existing_meta.file_type().is_symlink() {
                        continue;
                    }
                    let same_sidecar = is_same_file_identity(&extra_src, &dest_extra);
                    if !same_sidecar {
                        let bak = dest_dir_canon
                            .join(format!(".marquee-bak-{}", Uuid::new_v4().simple()));
                        if crate::media_fs::rename_noreplace(&dest_extra, &bak).is_err() {
                            continue;
                        }
                        overwritten_backup = Some((bak, dest_extra.clone()));
                    }
                }

                match atomic_transfer_file_with_group_fallback(&extra_src, &dest_extra, mode, perms, chown_group) {
                    Ok((extra_outcome, actual_extra_dest)) => {
                        if let Ok(rel) = actual_extra_dest.strip_prefix(&target_dir_canon)
                            && let Ok(rel_norm) = normalize_rel_path(rel)
                        {
                            extra_rel_paths.push(rel_norm);
                        }
                        extras.push(TransferredExtra {
                            src_abs: extra_src,
                            dest_abs: actual_extra_dest,
                            outcome: extra_outcome,
                            overwritten_backup,
                        });
                    }
                    Err(_) => {
                        if let Some((bak, orig)) = overwritten_backup
                            && bak.exists()
                            && let Err(rb_err) =
                                atomic_transfer_file(&bak, &orig, TransferMode::Move, None)
                        {
                            tracing::error!(
                                source_path = %bak.display(),
                                dest_path = %orig.display(),
                                error = %rb_err,
                                "Failed restoring overwritten sidecar backup after sidecar transfer failure"
                            );
                        }
                    }
                }
            }
        }
    }

    Ok(DiskTransferResult {
        outcome,
        actual_dest_abs,
        extra_rel_paths,
        extras,
        same_path_backup,
    })
}

/// Returns `true` when `sidecar_name_lower` belongs to a longer sibling video stem in the
/// same directory (e.g. `Dune.Part.Two.en.srt` must not be claimed by `Dune.mkv`).
pub(super) fn sidecar_belongs_to_sibling_video(
    sidecar_name_lower: &str,
    own_stem_lower: &str,
    other_video_stems_lower: &[String],
) -> bool {
    other_video_stems_lower.iter().any(|other| {
        other.len() > own_stem_lower.len()
            && other.starts_with(own_stem_lower)
            && sidecar_name_lower.starts_with(other)
            && sidecar_name_lower[other.len()..].starts_with('.')
    })
}

/// Sanitizes and caps a sidecar filename (`{dest_stem}.{raw_suffix}`) to <= 255 UTF-8 bytes.
/// Trims `dest_stem` first so compound subtitle tag suffixes (`.en.forced.srt`, `.en.sdh.srt`,
/// `.zh-Hans.ass`) stay intact and never collide across languages.
pub(super) fn sanitize_and_cap_sidecar_name(dest_stem: &str, raw_suffix: &str) -> String {
    let clean_suffix: String = raw_suffix
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            {
                '-'
            } else {
                c
            }
        })
        .collect();
    let full = format!("{dest_stem}.{clean_suffix}");
    if full.len() <= 255 {
        return full;
    }

    // Prefer keeping the entire subtitle suffix intact by trimming `dest_stem`.
    if clean_suffix.len() + 2 <= 255 {
        let stem_budget = 255 - clean_suffix.len() - 1;
        let trimmed_stem = trim_utf8_bytes(dest_stem, stem_budget).trim_end_matches(['.', '-', ' ']);
        if !trimmed_stem.is_empty() {
            return format!("{trimmed_stem}.{clean_suffix}");
        }
    }

    let ext_part = Path::new(&clean_suffix)
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty())
        .map(|e| format!(".{e}"))
        .unwrap_or_else(|| ".sub".to_string());
    let capped_suffix = trim_utf8_bytes(&clean_suffix, 200usize.saturating_sub(ext_part.len()))
        .trim_end_matches(['.', '-', ' ']);
    let final_suffix = format!("{capped_suffix}{ext_part}");
    let stem_budget = 255usize.saturating_sub(final_suffix.len() + 1);
    let trimmed_stem = trim_utf8_bytes(dest_stem, stem_budget).trim_end_matches(['.', '-', ' ']);
    let safe_stem = if trimmed_stem.is_empty() {
        "media"
    } else {
        trimmed_stem
    };
    format!("{safe_stem}.{final_suffix}")
}

fn trim_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    let mut end = s.len().min(max_bytes);
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn resolve_non_colliding_destination(
    root_path: &Path,
    target_dir: &Path,
    proposed_rel: &str,
    source_path: &Path,
    superseded_paths: &HashSet<PathBuf>,
) -> Result<(PathBuf, String), CoreError> {
    let target_dir_canon = ensure_within_root(root_path, target_dir)?;
    let initial_checked = ensure_within_root(root_path, &target_dir_canon.join(proposed_rel))?;
    let initial_preserving_case = target_dir_canon.join(proposed_rel);
    if std::fs::symlink_metadata(&initial_checked).is_err() {
        return Ok((initial_preserving_case, proposed_rel.to_string()));
    }

    if is_same_file_identity(source_path, &initial_checked)
        || superseded_paths
            .iter()
            .any(|sp| is_same_file_identity(sp, &initial_checked))
    {
        return Ok((initial_preserving_case, proposed_rel.to_string()));
    }

    let rel_path = Path::new(proposed_rel);
    let parent = rel_path.parent();
    let stem = rel_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("media");
    let ext = rel_path.extension().and_then(|e| e.to_str());

    for n in 2..=99 {
        let candidate_name = match ext {
            Some(e) if !e.is_empty() => format!("{stem} ({n}).{e}"),
            _ => format!("{stem} ({n})"),
        };
        let candidate_rel_buf = match parent {
            Some(p) if !p.as_os_str().is_empty() => p.join(&candidate_name),
            _ => PathBuf::from(&candidate_name),
        };
        let candidate_rel = normalize_rel_path(&candidate_rel_buf)?;
        let candidate_abs =
            ensure_within_root(root_path, &target_dir_canon.join(&candidate_rel))?;
        if std::fs::symlink_metadata(&candidate_abs).is_err() {
            return Ok((candidate_abs, candidate_rel));
        }
    }

    Err(CoreError::Conflict(format!(
        "Too many filename collisions at '{}'",
        initial_preserving_case.display()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_and_cap_sidecar_name_respects_255_utf8_byte_limit() {
        let stem = "Movie (2025)";
        let long_suffix = format!("{}.en.srt", "é".repeat(150));
        let capped = sanitize_and_cap_sidecar_name(stem, &long_suffix);
        assert!(capped.len() <= 255);
        assert!(capped.ends_with(".srt"));
        assert!(capped.starts_with("Movie (2025)."));

        // Long video stem trims stem rather than mangling `.en.forced.srt` / `.en.sdh.srt`.
        let long_stem = "A".repeat(248);
        let forced = sanitize_and_cap_sidecar_name(&long_stem, "en.forced.srt");
        let sdh = sanitize_and_cap_sidecar_name(&long_stem, "en.sdh.srt");
        assert!(forced.len() <= 255 && forced.ends_with(".en.forced.srt"));
        assert!(sdh.len() <= 255 && sdh.ends_with(".en.sdh.srt"));
        assert_ne!(forced, sdh);

        // Sibling video guard prevents Dune from claiming Dune.Part.Two.en.srt.
        assert!(sidecar_belongs_to_sibling_video(
            "dune.part.two.en.srt",
            "dune",
            &["dune.part.two".to_string()]
        ));
        assert!(!sidecar_belongs_to_sibling_video(
            "dune.en.srt",
            "dune",
            &["dune.part.two".to_string()]
        ));
    }

    #[cfg(unix)]
    #[test]
    fn resolve_non_colliding_destination_rejects_dangling_symlink_and_skips_regular_collisions() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("root");
        let target_dir = root.join("Movie (2025)");
        let src_dir = tmp.path().join("downloads");
        std::fs::create_dir_all(&target_dir).unwrap();
        std::fs::create_dir_all(&src_dir).unwrap();

        let source = src_dir.join("Movie.2025.mkv");
        std::fs::write(&source, b"video").unwrap();
        std::fs::write(target_dir.join("Movie (2025).mkv"), b"existing").unwrap();
        std::fs::write(target_dir.join("Movie (2025) (2).mkv"), b"existing2").unwrap();

        let (_dest_abs, rel) = resolve_non_colliding_destination(
            &root,
            &target_dir,
            "Movie (2025).mkv",
            &source,
            &HashSet::new(),
        )
        .expect("resolved");
        assert_eq!(rel, "Movie (2025) (3).mkv");

        // Dangling symlink occupying the next slot must be rejected rather than overwritten.
        symlink(
            tmp.path().join("does-not-exist.mkv"),
            target_dir.join("Movie (2025) (3).mkv"),
        )
        .unwrap();
        let err = resolve_non_colliding_destination(
            &root,
            &target_dir,
            "Movie (2025).mkv",
            &source,
            &HashSet::new(),
        )
        .unwrap_err();
        assert!(matches!(err, CoreError::Validation { .. }));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn retire_import_files_never_deletes_dest_on_same_inode_or_same_path_backup() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("root");
        let target_dir = root.join("Movie (2025)");
        let recycle_dir = tmp.path().join("recycle");
        std::fs::create_dir_all(&target_dir).unwrap();
        std::fs::create_dir_all(&recycle_dir).unwrap();

        let dest_abs = target_dir.join("Movie (2025).mkv");
        std::fs::write(&dest_abs, b"newly-imported-4k-remux").unwrap();

        // Hardlink with different case simulates a case-insensitive FS (SMB/APFS/NTFS)
        // where `movie (2025).mkv` and `Movie (2025).mkv` resolve to the same (dev, ino).
        let case_alias = target_dir.join("movie (2025).mkv");
        std::fs::hard_link(&dest_abs, &case_alias).unwrap();
        assert!(is_same_file_identity(&case_alias, &dest_abs));

        // Distinct old superseded file SHOULD be retired to recycle bin.
        let genuine_old = target_dir.join("Movie (2025) - 720p.mkv");
        std::fs::write(&genuine_old, b"old-720p").unwrap();

        // Staged backup of an overwritten path SHOULD be retired while its orig path is skipped.
        let bak_file = target_dir.join(".marquee-bak-1234");
        std::fs::write(&bak_file, b"backed-up-old").unwrap();
        let protected_orig = target_dir.join("Movie (2025) - Protected.mkv");
        std::fs::write(&protected_orig, b"protected-dest").unwrap();

        let cfg = MediaManagementConfig {
            recycle_bin_path: Some(recycle_dir.to_string_lossy().to_string()),
            delete_empty_folders: false,
            ..Default::default()
        };

        let recycled = retire_import_files(RetireFilesInput {
            cfg,
            root_path: root.clone(),
            old_root_path: root.clone(),
            dest_abs: dest_abs.clone(),
            same_path_backup: Some((bak_file.clone(), protected_orig.clone())),
            extra_backups: Vec::new(),
            replaced_abs_paths: vec![
                case_alias.clone(),
                protected_orig.clone(),
                genuine_old.clone(),
            ],
            reloc_replace_files: Vec::new(),
        })
        .await;

        assert!(dest_abs.exists(), "newly imported dest_abs must never be deleted");
        assert_eq!(std::fs::read(&dest_abs).unwrap(), b"newly-imported-4k-remux");
        assert!(case_alias.exists(), "same-inode case alias must be skipped");
        assert!(protected_orig.exists(), "same_path_backup orig path must be skipped");
        assert!(!bak_file.exists(), "staged backup file should be retired");
        assert!(!genuine_old.exists(), "distinct superseded file should be retired");
        assert_eq!(recycled.len(), 2);
    }

    #[test]
    fn rollback_disk_transfer_sync_reports_partial_failures_and_logs() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let missing_dest = tmp.path().join("nonexistent-dest.mkv");
        let missing_src = tmp.path().join("no-such-dir").join("source.mkv");

        // Moved rollback fails because missing_dest does not exist on disk.
        let failures = rollback_disk_transfer_sync(
            &missing_src,
            &missing_dest,
            DiskTransferResult {
                outcome: TransferOutcome::Moved,
                actual_dest_abs: missing_dest.clone(),
                extra_rel_paths: Vec::new(),
                extras: Vec::new(),
                same_path_backup: None,
            },
        );
        assert_eq!(failures.len(), 1);
        assert!(failures[0].contains("restore primary"));

        let err = append_rollback_warning(CoreError::Conflict("DB commit failed".into()), &failures);
        assert!(err.to_string().contains("partial disk rollback failed"));
    }

    #[test]
    fn required_extra_space_bytes_accounts_for_cross_device_hardlink_and_move() {
        let size = 10_000_000_000_i64;
        // Copy always requires destination free space.
        assert_eq!(
            required_extra_space_bytes(TransferMode::Copy, size, false),
            size as u64
        );
        assert_eq!(
            required_extra_space_bytes(TransferMode::Copy, size, true),
            size as u64
        );
        // Same-device hardlink/move requires 0 extra destination bytes.
        assert_eq!(
            required_extra_space_bytes(TransferMode::HardlinkOrCopy, size, false),
            0
        );
        assert_eq!(
            required_extra_space_bytes(TransferMode::Move, size, false),
            0
        );
        // Cross-device hardlink/move falls back to full copy, so it must reserve src_size!
        assert_eq!(
            required_extra_space_bytes(TransferMode::HardlinkOrCopy, size, true),
            size as u64
        );
        assert_eq!(
            required_extra_space_bytes(TransferMode::Move, size, true),
            size as u64
        );
    }
}
