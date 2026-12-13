use std::collections::HashSet;
use std::path::{Path, PathBuf};

use marquee_domain::hygiene::{CompiledHygienePolicy, HygieneVerdict};
use marquee_domain::naming::MediaManagementConfig;
use uuid::Uuid;

use crate::error::CoreError;
use crate::media_fs::{
    TransferMode, TransferOutcome, atomic_transfer_file, check_minimum_free_space,
    ensure_within_root, move_to_recycle_bin, move_to_recycle_bin_as, normalize_rel_path,
    prune_empty_dirs_up_to, resolve_target_base_dir,
};

pub(super) struct TransferredExtra {
    pub(super) src_abs: PathBuf,
    pub(super) dest_abs: PathBuf,
    pub(super) outcome: TransferOutcome,
    pub(super) overwritten_backup: Option<(PathBuf, PathBuf)>,
}

pub(super) struct DiskTransferResult {
    pub(super) outcome: TransferOutcome,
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

pub(super) async fn prepare_and_transfer_import(
    input: PrepareTransferInput,
) -> Result<PreparedImportTransfer, CoreError> {
    tokio::task::spawn_blocking(move || {
        let (target_dir, is_standalone_file) =
            resolve_target_base_dir(&input.root_path, &input.target_folder_rel)?;
        let (old_target_dir, _) =
            resolve_target_base_dir(&input.old_root_path, &input.old_folder_rel)?;
        let extra_space_bytes = if input.transfer_mode == TransferMode::Copy {
            u64::try_from(input.size_bytes).unwrap_or(0)
        } else {
            0
        };
        check_minimum_free_space(
            &target_dir,
            input.cfg.minimum_free_space_mb,
            extra_space_bytes,
        )?;

        let source_canon = std::fs::canonicalize(&input.source_path).ok();
        let mut superseded_paths_abs: HashSet<PathBuf> = HashSet::new();
        let mut replaced_abs_paths: Vec<PathBuf> = Vec::new();
        let mut other_superseded_ids: Vec<i64> = Vec::new();
        let mut replaced_rel_paths: Vec<String> = Vec::new();
        let mut superseded_ids: Vec<i64> = Vec::new();

        for (fid, rel) in input.superseded_entries {
            superseded_ids.push(fid);
            if let Ok(abs) = ensure_within_root(&input.old_root_path, &old_target_dir.join(&rel)) {
                let is_same_as_source = source_canon.as_ref().is_some_and(|sc| *sc == abs);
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

        let (dest_abs, final_rel_path) = resolve_non_colliding_destination(
            &input.root_path,
            &target_dir,
            &input.proposed_rel,
            &input.source_path,
            &superseded_paths_abs,
        )?;

        let updated_standalone_folder_path = if is_standalone_file {
            let root_canon =
                std::fs::canonicalize(&input.root_path).unwrap_or_else(|_| input.root_path.clone());
            dest_abs
                .strip_prefix(&root_canon)
                .ok()
                .and_then(|p| normalize_rel_path(p).ok())
        } else {
            None
        };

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

        Ok::<_, CoreError>(PreparedImportTransfer {
            dest_abs,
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

pub(super) async fn rollback_disk_transfer(
    source_path: PathBuf,
    dest_abs: PathBuf,
    disk_transfer: DiskTransferResult,
) {
    let _ = tokio::task::spawn_blocking(move || {
        for extra in disk_transfer.extras.into_iter().rev() {
            match extra.outcome {
                TransferOutcome::Moved => {
                    let _ = atomic_transfer_file(
                        &extra.dest_abs,
                        &extra.src_abs,
                        TransferMode::Move,
                        None,
                    );
                }
                TransferOutcome::Copied | TransferOutcome::Hardlinked => {
                    let _ = std::fs::remove_file(&extra.dest_abs);
                }
                TransferOutcome::AlreadyInPlace => {}
            }
            if let Some((bak, orig)) = extra.overwritten_backup
                && bak.exists()
            {
                let _ = atomic_transfer_file(&bak, &orig, TransferMode::Move, None);
            }
        }
        match disk_transfer.outcome {
            TransferOutcome::Moved => {
                let _ = atomic_transfer_file(&dest_abs, &source_path, TransferMode::Move, None);
            }
            TransferOutcome::Copied | TransferOutcome::Hardlinked => {
                let _ = std::fs::remove_file(&dest_abs);
            }
            TransferOutcome::AlreadyInPlace => {}
        }
        if let Some((bak, orig)) = disk_transfer.same_path_backup
            && bak.exists()
        {
            let _ = atomic_transfer_file(&bak, &orig, TransferMode::Move, None);
        }
    })
    .await;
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
            if old_path == input.dest_abs {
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

    let is_same_file_in_place = match (
        std::fs::canonicalize(source_path),
        std::fs::canonicalize(dest_abs),
    ) {
        (Ok(sc), Ok(dc)) => sc == dc,
        _ => false,
    };

    let mut same_path_backup: Option<(PathBuf, PathBuf)> = None;
    if !is_same_file_in_place
        && std::fs::symlink_metadata(dest_abs).is_ok()
        && let Ok(dest_canon) = std::fs::canonicalize(dest_abs)
        && superseded_paths.contains(&dest_canon)
        && let Some(parent) = dest_abs.parent()
    {
        let bak = parent.join(format!(".marquee-bak-{}", Uuid::new_v4().simple()));
        std::fs::rename(dest_abs, &bak).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed staging backup of superseded file '{}': {e}",
                dest_abs.display()
            ))
        })?;
        same_path_backup = Some((bak, dest_abs.to_path_buf()));
    }

    let outcome = match atomic_transfer_file(source_path, dest_abs, mode, perms) {
        Ok(o) => o,
        Err(err) => {
            if let Some((bak, orig)) = &same_path_backup
                && bak.exists()
            {
                let _ = atomic_transfer_file(bak, orig, TransferMode::Move, None);
            }
            return Err(err);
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
            dest_abs.parent(),
            dest_abs.file_stem().and_then(|s| s.to_str()),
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
            for entry in entries.filter_map(Result::ok) {
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if ft.is_symlink() || !ft.is_file() {
                    continue;
                }
                let extra_src = entry.path();
                if extra_src == source_path {
                    continue;
                }
                let Some(name) = extra_src.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if !name.to_ascii_lowercase().starts_with(&prefix_lower) {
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
                let dest_extra_name = sanitize_and_cap_sidecar_name(dest_stem, suffix);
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
                    let same_sidecar = matches!(
                        (
                            std::fs::canonicalize(&extra_src),
                            std::fs::canonicalize(&dest_extra),
                        ),
                        (Ok(sc), Ok(dc)) if sc == dc
                    );
                    if !same_sidecar {
                        let bak = dest_dir_canon
                            .join(format!(".marquee-bak-{}", Uuid::new_v4().simple()));
                        if std::fs::rename(&dest_extra, &bak).is_err() {
                            continue;
                        }
                        overwritten_backup = Some((bak, dest_extra.clone()));
                    }
                }

                match atomic_transfer_file(&extra_src, &dest_extra, mode, perms) {
                    Ok(extra_outcome) => {
                        if let Ok(rel) = dest_extra.strip_prefix(&target_dir_canon)
                            && let Ok(rel_norm) = normalize_rel_path(rel)
                        {
                            extra_rel_paths.push(rel_norm);
                        }
                        extras.push(TransferredExtra {
                            src_abs: extra_src,
                            dest_abs: dest_extra,
                            outcome: extra_outcome,
                            overwritten_backup,
                        });
                    }
                    Err(_) => {
                        if let Some((bak, orig)) = overwritten_backup
                            && bak.exists()
                        {
                            let _ = atomic_transfer_file(&bak, &orig, TransferMode::Move, None);
                        }
                    }
                }
            }
        }
    }

    Ok(DiskTransferResult {
        outcome,
        extra_rel_paths,
        extras,
        same_path_backup,
    })
}

fn sanitize_and_cap_sidecar_name(dest_stem: &str, raw_suffix: &str) -> String {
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

    let ext_part = Path::new(&clean_suffix)
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty())
        .map(|e| format!(".{e}"))
        .unwrap_or_else(|| ".sub".to_string());
    let prefix_str = format!("{dest_stem}.");
    let budget = 255usize.saturating_sub(prefix_str.len() + ext_part.len());
    let stem_suffix = clean_suffix
        .strip_suffix(&ext_part)
        .unwrap_or(&clean_suffix);
    let mut end = stem_suffix.len().min(budget);
    while end > 0 && !stem_suffix.is_char_boundary(end) {
        end -= 1;
    }
    let trimmed_mid = stem_suffix[..end].trim_end_matches(['.', '-', ' ']);
    if trimmed_mid.is_empty() {
        format!(
            "{}{}",
            trim_utf8_bytes(dest_stem, 255usize.saturating_sub(ext_part.len())),
            ext_part
        )
    } else {
        format!("{prefix_str}{trimmed_mid}{ext_part}")
    }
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

    if let (Ok(sc), Ok(dc)) = (
        std::fs::canonicalize(source_path),
        std::fs::canonicalize(&initial_checked),
    ) && (sc == dc || superseded_paths.contains(&dc))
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
}
