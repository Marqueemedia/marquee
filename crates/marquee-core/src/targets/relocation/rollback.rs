//! Relocation rollback, same-file matching, sidecar discovery, and filename disambiguation.
//!
//! Owns `paths_refer_to_same_file`, `collect_matching_sidecars`, `remap_sidecar_filename`,
//! `disambiguate_dest_file_path`, `rollback_transferred_pairs`, and `append_rollback_warning`.
//! Does *not* perform forward file transfers (`relocation::disk`) or post-commit cleanup
//! (`relocation::cleanup`).
//! Invariants: excludes sidecars belonging to longer sibling video stems, restores via `noreplace`
//! (except case-only aliases), and never drops occupied-path or `.marquee-bak-*` rollback errors.

use std::path::{Path, PathBuf};

use marquee_domain::parser::is_video_file;

use crate::error::CoreError;
use crate::media_fs::{atomic_move_noreplace_with_group_fallback, is_case_only_same_file};

const SIDECAR_EXTENSIONS: &[&str] = &[
    "srt", "ass", "ssa", "sub", "idx", "vtt", "sup", "nfo", "jpg", "jpeg", "png", "webp",
];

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
    let mut sub_dirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path == media_file {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.file_type().is_dir() {
            if let Some(name) = entry.file_name().to_str()
                && (name.eq_ignore_ascii_case("subs") || name.eq_ignore_ascii_case("subtitles"))
            {
                sub_dirs.push(path);
            }
            continue;
        }
        if !meta.file_type().is_file() {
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

    // Also include regular non-symlink sidecars inside immediate `Subs/` or `Subtitles/` dirs.
    for sub_dir in sub_dirs {
        let Ok(sub_entries) = std::fs::read_dir(&sub_dir) else {
            continue;
        };
        for entry in sub_entries.flatten() {
            let p = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                continue;
            }
            dir_files.push(p);
        }
    }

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

pub(super) fn remap_sidecar_filename(sc_name: &str, old_stem: &str, new_stem: &str) -> String {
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

pub(super) fn disambiguate_dest_file_path(dest: &Path, label: &str) -> PathBuf {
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

pub(super) fn fail_with_rollback(
    err: CoreError,
    transferred_pairs: &[(PathBuf, PathBuf)],
    staged_backups: &[(PathBuf, PathBuf, PathBuf)],
) -> CoreError {
    let rb_fail = rollback_transferred_pairs(transferred_pairs, staged_backups);
    append_rollback_warning(err, &rb_fail)
}
