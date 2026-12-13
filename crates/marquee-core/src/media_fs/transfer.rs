use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use walkdir::WalkDir;

use super::paths::{ensure_within_root, normalize_rel_path, validate_recycle_bin_path};
use crate::error::CoreError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferMode {
    HardlinkOrCopy,
    Copy,
    Move,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferOutcome {
    Hardlinked,
    Copied,
    Moved,
    AlreadyInPlace,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RecycleBinCleanupSummary {
    pub deleted_files: usize,
    pub freed_bytes: u64,
    pub pruned_dirs: usize,
}

fn is_cross_device_error(err: &std::io::Error) -> bool {
    if err.kind() == ErrorKind::CrossesDevices {
        return true;
    }
    #[cfg(unix)]
    {
        err.raw_os_error() == Some(18) // EXDEV
    }
    #[cfg(windows)]
    {
        err.raw_os_error() == Some(17) // ERROR_NOT_SAME_DEVICE
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

fn ensure_regular_non_symlink_file(path: &Path, role: &str) -> Result<(), CoreError> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "Failed reading metadata for {role} '{}': {e}",
            path.display()
        ))
    })?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        return Err(CoreError::validation(
            format!("Refusing to operate on symlink {role} '{}'", path.display()),
            Some("path"),
        ));
    }
    if !ft.is_file() {
        return Err(CoreError::validation(
            format!(
                "Refusing to operate on non-regular {role} '{}' (directories are not allowed)",
                path.display()
            ),
            Some("path"),
        ));
    }
    Ok(())
}

pub fn atomic_transfer_file(
    src: &Path,
    dest: &Path,
    mode: TransferMode,
    perms: Option<(&str, &str)>,
) -> Result<TransferOutcome, CoreError> {
    ensure_regular_non_symlink_file(src, "transfer source")?;

    let dest_meta = std::fs::symlink_metadata(dest).ok();
    if let Some(ref meta) = dest_meta
        && !meta.file_type().is_symlink()
        && meta.file_type().is_dir()
    {
        return Err(CoreError::validation(
            format!(
                "Refusing to transfer file onto existing directory '{}'",
                dest.display()
            ),
            Some("path"),
        ));
    }
    let dest_is_symlink = dest_meta
        .as_ref()
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false);

    if !dest_is_symlink
        && let (Ok(src_c), Ok(dest_c)) = (std::fs::canonicalize(src), std::fs::canonicalize(dest))
        && src_c == dest_c
    {
        let same_parent = matches!(
            (
                src.parent().and_then(|p| std::fs::canonicalize(p).ok()),
                dest.parent().and_then(|p| std::fs::canonicalize(p).ok()),
            ),
            (Some(sp), Some(dp)) if sp == dp
        );
        let casing_matches = src_c.file_name() == dest.file_name();
        if mode != TransferMode::Move || (same_parent && casing_matches) {
            return Ok(TransferOutcome::AlreadyInPlace);
        }
        // Handle true case-only rename safely via intermediate temp sibling.
        let parent = dest.parent().ok_or_else(|| {
            CoreError::Internal(anyhow::anyhow!("Destination path has no parent directory"))
        })?;
        let tmp = parent.join(format!(".marquee-tmp-{}", Uuid::new_v4().simple()));
        std::fs::rename(src, &tmp).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed staging case-only rename '{}' -> '{}': {e}",
                src.display(),
                tmp.display()
            ))
        })?;
        if let Err(e) = std::fs::rename(&tmp, dest) {
            let _ = std::fs::rename(&tmp, src);
            return Err(CoreError::Internal(anyhow::anyhow!(
                "Failed finishing rename '{}' -> '{}': {e}",
                tmp.display(),
                dest.display()
            )));
        }
        apply_file_permissions(dest, perms);
        return Ok(TransferOutcome::Moved);
    }

    let parent = dest.parent().ok_or_else(|| {
        CoreError::Internal(anyhow::anyhow!("Destination path has no parent directory"))
    })?;
    create_dir_all_with_perms(parent, perms.map(|(dir_mode, _)| dir_mode))?;

    let tmp = parent.join(format!(".marquee-tmp-{}", Uuid::new_v4().simple()));
    let _cleanup = TempFileGuard(&tmp);

    let outcome = match mode {
        TransferMode::HardlinkOrCopy => match std::fs::hard_link(src, &tmp) {
            Ok(()) => {
                std::fs::rename(&tmp, dest).map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!(
                        "Failed renaming hardlinked temp '{}' to '{}': {e}",
                        tmp.display(),
                        dest.display()
                    ))
                })?;
                TransferOutcome::Hardlinked
            }
            Err(_) => {
                let _ = std::fs::remove_file(&tmp);
                copy_to_tmp_and_rename(src, &tmp, dest)?;
                TransferOutcome::Copied
            }
        },
        TransferMode::Copy => {
            copy_to_tmp_and_rename(src, &tmp, dest)?;
            TransferOutcome::Copied
        }
        TransferMode::Move => match std::fs::rename(src, dest) {
            Ok(()) => TransferOutcome::Moved,
            Err(e) if is_cross_device_error(&e) => {
                copy_to_tmp_and_rename(src, &tmp, dest)?;
                if let Err(rm_err) = std::fs::remove_file(src) {
                    let _ = std::fs::remove_file(dest);
                    return Err(CoreError::Internal(anyhow::anyhow!(
                        "Moved file copied to '{}' but failed removing source '{}': {rm_err}",
                        dest.display(),
                        src.display()
                    )));
                }
                TransferOutcome::Moved
            }
            Err(e) => {
                return Err(CoreError::Internal(anyhow::anyhow!(
                    "Failed moving '{}' to '{}': {e}",
                    src.display(),
                    dest.display()
                )));
            }
        },
    };

    apply_file_permissions(dest, perms);
    Ok(outcome)
}

struct TempFileGuard<'a>(&'a Path);

impl Drop for TempFileGuard<'_> {
    fn drop(&mut self) {
        if std::fs::symlink_metadata(self.0).is_ok() {
            let _ = std::fs::remove_file(self.0);
        }
    }
}

fn copy_to_tmp_and_rename(src: &Path, tmp: &Path, dest: &Path) -> Result<(), CoreError> {
    std::fs::copy(src, tmp).map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "Failed copying '{}' to temp '{}': {e}",
            src.display(),
            tmp.display()
        ))
    })?;
    std::fs::rename(tmp, dest).map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "Failed renaming temp '{}' to '{}': {e}",
            tmp.display(),
            dest.display()
        ))
    })?;
    Ok(())
}

pub(super) fn parse_safe_unix_mode(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    if !(3..=4).contains(&trimmed.len()) || !trimmed.chars().all(|c| matches!(c, '0'..='7')) {
        return None;
    }
    let mode = u32::from_str_radix(trimmed, 8).ok()?;
    if mode <= 0o777 && (mode & 0o700) != 0 {
        Some(mode)
    } else {
        None
    }
}

pub(crate) fn create_dir_all_with_perms(
    dir: &Path,
    dir_mode: Option<&str>,
) -> Result<(), CoreError> {
    let mut to_create = Vec::new();
    let mut cur = dir.to_path_buf();
    while !cur.exists() {
        to_create.push(cur.clone());
        if !cur.pop() {
            break;
        }
    }
    if !to_create.is_empty() {
        std::fs::create_dir_all(dir).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed creating directory '{}': {e}",
                dir.display()
            ))
        })?;
        #[cfg(unix)]
        if let Some(mode) = dir_mode.and_then(parse_safe_unix_mode) {
            use std::os::unix::fs::PermissionsExt;
            for created_dir in to_create.into_iter().rev() {
                if let Ok(meta) = std::fs::symlink_metadata(&created_dir)
                    && !meta.file_type().is_symlink()
                    && meta.file_type().is_dir()
                {
                    let _ = std::fs::set_permissions(
                        &created_dir,
                        std::fs::Permissions::from_mode(mode),
                    );
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = dir_mode;
    Ok(())
}

fn apply_file_permissions(path: &Path, perms: Option<(&str, &str)>) {
    #[cfg(unix)]
    if let Some((_, file_mode)) = perms
        && let Some(mode) = parse_safe_unix_mode(file_mode)
        && let Ok(meta) = std::fs::symlink_metadata(path)
        && !meta.file_type().is_symlink()
        && meta.file_type().is_file()
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    let _ = (path, perms);
}

pub fn move_to_recycle_bin(
    file_path: &Path,
    root_path: &Path,
    recycle_bin_path: &Path,
) -> Result<PathBuf, CoreError> {
    move_to_recycle_bin_as(file_path, file_path, root_path, recycle_bin_path)
}

pub fn move_to_recycle_bin_as(
    src_path: &Path,
    logical_path: &Path,
    root_path: &Path,
    recycle_bin_path: &Path,
) -> Result<PathBuf, CoreError> {
    ensure_regular_non_symlink_file(src_path, "recycle source")?;
    validate_recycle_bin_path(recycle_bin_path)?;
    create_dir_all_with_perms(recycle_bin_path, None)?;

    let raw_rel = match (
        std::fs::canonicalize(logical_path),
        std::fs::canonicalize(root_path),
    ) {
        (Ok(fc), Ok(rc)) if fc.starts_with(&rc) => fc
            .strip_prefix(&rc)
            .ok()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf),
        _ => logical_path
            .strip_prefix(root_path)
            .ok()
            .map(Path::to_path_buf),
    };

    let safe_rel = raw_rel
        .as_deref()
        .and_then(|p| normalize_rel_path(p).ok())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            logical_path
                .file_name()
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("deleted_file"))
        });

    let mut dest = ensure_within_root(recycle_bin_path, &recycle_bin_path.join(&safe_rel))?;
    if std::fs::symlink_metadata(&dest).is_ok() {
        let ts = Utc::now().format("%Y%m%d%H%M%S").to_string();
        let short = &Uuid::new_v4().simple().to_string()[..8];
        let stem = dest
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("file");
        let ext = dest.extension().and_then(|e| e.to_str());
        let renamed = match ext {
            Some(e) if !e.is_empty() => format!("{stem}.{ts}.{short}.{e}"),
            _ => format!("{stem}.{ts}.{short}"),
        };
        let parent_dir = dest.parent().unwrap_or(recycle_bin_path);
        dest = ensure_within_root(recycle_bin_path, &parent_dir.join(renamed))?;
    }

    atomic_transfer_file(src_path, &dest, TransferMode::Move, None)?;
    // Touch mtime so recycle-bin expiration counts from deletion time even on read-only files.
    let now = SystemTime::now();
    if let Ok(file) = std::fs::OpenOptions::new().write(true).open(&dest) {
        let _ = file.set_modified(now);
    } else if let Ok(file) = std::fs::File::open(&dest) {
        let _ = file.set_modified(now);
    }
    Ok(dest)
}

pub fn prune_empty_dirs_up_to(start_dir: &Path, stop_at_root: &Path) -> usize {
    let Ok(root_canon) = std::fs::canonicalize(stop_at_root) else {
        return 0;
    };
    let mut removed = 0usize;
    let mut current = start_dir.to_path_buf();
    loop {
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if !meta.file_type().is_symlink() && meta.file_type().is_dir() => {}
            _ => break,
        }
        let Ok(curr_canon) = std::fs::canonicalize(&current) else {
            break;
        };
        if curr_canon == root_canon || !curr_canon.starts_with(&root_canon) {
            break;
        }
        let Ok(mut entries) = std::fs::read_dir(&curr_canon) else {
            break;
        };
        if entries.next().is_some() {
            break;
        }
        if std::fs::remove_dir(&curr_canon).is_err() {
            break;
        }
        removed += 1;
        if !current.pop() {
            break;
        }
    }
    removed
}

pub fn cleanup_expired_recycle_bin(
    recycle_bin_path: &Path,
    cleanup_days: u32,
) -> Result<RecycleBinCleanupSummary, CoreError> {
    if cleanup_days == 0 {
        return Ok(RecycleBinCleanupSummary::default());
    }
    validate_recycle_bin_path(recycle_bin_path)?;
    match std::fs::symlink_metadata(recycle_bin_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(CoreError::validation(
                    "recycle_bin_path must be a non-symlink directory",
                    Some("recycle_bin_path"),
                ));
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Ok(RecycleBinCleanupSummary::default());
        }
        Err(e) => {
            return Err(CoreError::Internal(anyhow::anyhow!(
                "Failed inspecting recycle bin '{}': {e}",
                recycle_bin_path.display()
            )));
        }
    }
    let bin_canon = std::fs::canonicalize(recycle_bin_path).map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "Failed canonicalizing recycle bin '{}': {e}",
            recycle_bin_path.display()
        ))
    })?;
    let max_age = Duration::from_secs(u64::from(cleanup_days) * 86_400);
    let now = SystemTime::now();
    let mut summary = RecycleBinCleanupSummary::default();

    for entry in WalkDir::new(&bin_canon)
        .follow_links(false)
        .contents_first(true)
        .into_iter()
        .filter_map(Result::ok)
    {
        let path = entry.path();
        if path == bin_canon || entry.file_type().is_symlink() {
            continue;
        }
        if entry.file_type().is_file() {
            if let Ok(meta) = entry.metadata()
                && let Ok(modified) = meta.modified()
                && let Ok(elapsed) = now.duration_since(modified)
                && elapsed >= max_age
                && std::fs::remove_file(path).is_ok()
            {
                summary.deleted_files += 1;
                summary.freed_bytes = summary.freed_bytes.saturating_add(meta.len());
            }
        } else if entry.file_type().is_dir()
            && let Ok(mut rd) = std::fs::read_dir(path)
            && rd.next().is_none()
            && std::fs::remove_dir(path).is_ok()
        {
            summary.pruned_dirs += 1;
        }
    }

    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_safe_unix_mode_validates_octal_and_owner_bits() {
        assert_eq!(parse_safe_unix_mode("755"), Some(0o755));
        assert_eq!(parse_safe_unix_mode("0644"), Some(0o644));
        assert_eq!(parse_safe_unix_mode("000"), None);
        assert_eq!(parse_safe_unix_mode("4755"), None);
        assert_eq!(parse_safe_unix_mode("999"), None);
    }

    #[cfg(unix)]
    #[test]
    fn atomic_transfer_does_not_treat_symlink_to_src_as_already_in_place() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src.mkv");
        let dest = tmp.path().join("dest.mkv");
        std::fs::write(&src, b"video").unwrap();
        std::os::unix::fs::symlink(&src, &dest).unwrap();

        let outcome = atomic_transfer_file(&src, &dest, TransferMode::Copy, None).unwrap();
        assert_eq!(outcome, TransferOutcome::Copied);
        assert!(!std::fs::symlink_metadata(&dest).unwrap().file_type().is_symlink());
    }

    #[cfg(unix)]
    #[test]
    fn move_to_recycle_bin_refreshes_mtime_even_on_read_only_file() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("lib");
        let bin = tmp.path().join("recycle");
        std::fs::create_dir_all(&root).unwrap();
        let file_path = root.join("old.mkv");
        std::fs::write(&file_path, b"old-content").unwrap();

        let old_time = SystemTime::now() - Duration::from_secs(10 * 86_400);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&file_path)
            .unwrap()
            .set_modified(old_time)
            .unwrap();
        std::fs::set_permissions(&file_path, std::fs::Permissions::from_mode(0o444)).unwrap();

        let recycled = move_to_recycle_bin(&file_path, &root, &bin).unwrap();
        let mtime = std::fs::metadata(&recycled).unwrap().modified().unwrap();
        let age = SystemTime::now().duration_since(mtime).unwrap_or_default();
        assert!(
            age < Duration::from_secs(60),
            "recycled read-only file mtime must be refreshed to deletion time (age={age:?})"
        );
    }

    #[cfg(unix)]
    #[test]
    fn atomic_transfer_and_recycle_bin_reject_directories_and_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("lib");
        let subdir = root.join("Movie (2024)");
        let bin = tmp.path().join("recycle");
        std::fs::create_dir_all(&subdir).unwrap();
        let real_file = subdir.join("movie.mkv");
        std::fs::write(&real_file, b"video").unwrap();
        let link_file = subdir.join("link.mkv");
        std::os::unix::fs::symlink(&real_file, &link_file).unwrap();

        // Directory sources must be rejected by both atomic_transfer_file and move_to_recycle_bin.
        assert!(atomic_transfer_file(&subdir, &tmp.path().join("out"), TransferMode::Move, None).is_err());
        assert!(move_to_recycle_bin(&subdir, &root, &bin).is_err());
        assert!(subdir.exists(), "directory must remain untouched on disk");

        // Symlink sources must be rejected by both atomic_transfer_file and move_to_recycle_bin.
        assert!(atomic_transfer_file(&link_file, &tmp.path().join("out.mkv"), TransferMode::Move, None).is_err());
        assert!(move_to_recycle_bin(&link_file, &root, &bin).is_err());
        assert!(std::fs::symlink_metadata(&link_file).is_ok());

        // Transferring a regular file onto an existing directory must also fail.
        assert!(atomic_transfer_file(&real_file, &subdir, TransferMode::Move, None).is_err());
        assert!(real_file.exists());
    }
}
