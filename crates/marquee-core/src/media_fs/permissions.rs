//! Unix permission, group-ownership, and directory creation helpers for `media_fs`.
//!
//! Owns `parse_safe_unix_mode`, `resolve_chown_group`, `resolve_unix_gid`, `fapply_file_perms_and_group`,
//! `apply_file_permissions`, `apply_group_ownership`, and `create_dir_all_with_perms*`.
//! Does *not* own file transfer orchestration (`media_fs::transfer`) or path confinement (`media_fs::paths`).
//! Invariants: never follows leaf symlinks (`O_NOFOLLOW` / `AT_SYMLINK_NOFOLLOW`) and applies mode/gid on
//! open descriptors before rename when creating new files.

use std::path::Path;

use marquee_domain::naming::MediaManagementConfig;

use crate::error::CoreError;

/// Returns the configured non-empty `chown_group` independently of `set_permissions`.
pub(crate) fn resolve_chown_group(cfg: &MediaManagementConfig) -> Option<&str> {
    cfg.chown_group
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(crate) fn parse_safe_unix_mode(raw: &str) -> Option<u32> {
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

pub(super) fn fapply_file_perms_and_group(
    file: &std::fs::File,
    perms: Option<(&str, &str)>,
    chown_group: Option<&str>,
) {
    #[cfg(unix)]
    {
        if let Some((_, file_mode)) = perms
            && let Some(mode) = parse_safe_unix_mode(file_mode)
        {
            let _ = rustix::fs::fchmod(file, rustix::fs::Mode::from_bits_truncate(mode as _));
        }
        if let Some(group) = chown_group
            && let Some(gid) = resolve_unix_gid(group)
        {
            let _ = rustix::fs::fchown(file, None, Some(rustix::fs::Gid::from_raw(gid)));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (file, perms, chown_group);
    }
}

pub(crate) fn create_dir_all_with_perms(
    dir: &Path,
    dir_mode: Option<&str>,
) -> Result<(), CoreError> {
    create_dir_all_with_perms_and_group(dir, dir_mode, None)
}

pub(crate) fn create_dir_all_with_perms_and_group(
    dir: &Path,
    dir_mode: Option<&str>,
    chown_group: Option<&str>,
) -> Result<(), CoreError> {
    let mut to_create = Vec::new();
    let mut cur = dir.to_path_buf();
    while std::fs::symlink_metadata(&cur).is_err() {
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
        {
            use rustix::fs::{AtFlags, Gid, Mode, OFlags, chownat, fchmod, open};

            let mode_opt = dir_mode.and_then(parse_safe_unix_mode);
            let gid_opt = chown_group.and_then(resolve_unix_gid);
            for created_dir in to_create.into_iter().rev() {
                if let Some(mode) = mode_opt
                    && let Ok(fd) = open(
                        &created_dir,
                        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                        Mode::empty(),
                    )
                {
                    let _ = fchmod(&fd, Mode::from_bits_truncate(mode as _));
                    if let Some(gid) = gid_opt {
                        let _ = rustix::fs::fchown(&fd, None, Some(Gid::from_raw(gid)));
                    }
                    continue;
                }
                if let Some(gid) = gid_opt {
                    let _ = chownat(
                        rustix::fs::CWD,
                        &created_dir,
                        None,
                        Some(Gid::from_raw(gid)),
                        AtFlags::SYMLINK_NOFOLLOW,
                    );
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = (dir_mode, chown_group);
    Ok(())
}

#[cfg(any(unix, test))]
pub(super) fn parse_group_gid_from_etc_group(contents: &str, group_name: &str) -> Option<u32> {
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split(':');
        let Some(name) = parts.next() else {
            continue;
        };
        let Some(_pw) = parts.next() else {
            continue;
        };
        let Some(gid_str) = parts.next() else {
            continue;
        };
        if name == group_name {
            return gid_str.trim().parse::<u32>().ok();
        }
    }
    None
}

#[cfg(unix)]
pub(crate) fn resolve_unix_gid(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(gid) = trimmed.parse::<u32>() {
        return Some(gid);
    }
    // Pure-Rust `/etc/group` lookup (avoids unsafe libc `getgrnam`).
    let contents = std::fs::read_to_string("/etc/group").ok()?;
    parse_group_gid_from_etc_group(&contents, trimmed)
}

pub(crate) fn apply_group_ownership(path: &Path, chown_group: Option<&str>) {
    #[cfg(unix)]
    if let Some(group) = chown_group
        && let Some(gid) = resolve_unix_gid(group)
    {
        let _ = rustix::fs::chownat(
            rustix::fs::CWD,
            path,
            None,
            Some(rustix::fs::Gid::from_raw(gid)),
            rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
        );
    }
    #[cfg(not(unix))]
    let _ = (path, chown_group);
}

pub(crate) fn apply_file_permissions(path: &Path, perms: Option<(&str, &str)>) {
    #[cfg(unix)]
    if let Some((_, file_mode)) = perms
        && let Some(mode) = parse_safe_unix_mode(file_mode)
    {
        use rustix::fs::{Mode, OFlags, fchmod, open};
        if let Ok(fd) = open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        ) {
            let file = std::fs::File::from(fd);
            if file
                .metadata()
                .is_ok_and(|meta| meta.file_type().is_file())
            {
                let _ = fchmod(&file, Mode::from_bits_truncate(mode as _));
            }
        }
    }
    #[cfg(not(unix))]
    let _ = (path, perms);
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

    #[test]
    fn parse_group_gid_skips_blank_and_comment_lines() {
        let sample = "\n# comment\nmalformed\nroot:x:0:\nmedia:x:1001:alice\n";
        assert_eq!(parse_group_gid_from_etc_group(sample, "media"), Some(1001));
    }

    #[test]
    fn resolve_chown_group_is_independent_of_set_permissions() {
        let cfg = MediaManagementConfig {
            set_permissions: false,
            chown_group: Some("  media  ".to_string()),
            ..MediaManagementConfig::default()
        };
        assert_eq!(resolve_chown_group(&cfg), Some("media"));
    }
}
