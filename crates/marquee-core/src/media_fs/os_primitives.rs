//! Low-level OS filesystem primitives (`rustix` syscalls, symlink-safe opens, atomic renames).
//!
//! Owns `open_regular_file_nofollow`, `sync_parent_dir`, `rename_noreplace`, `try_ficlone`,
//! and OS errno classifiers (`EXDEV`, `ENAMETOOLONG`, transient SMB/Windows rename locks).
//! Does *not* own media transfer policy (`media_fs::transfer`) or recycle bin (`media_fs::recycle_bin`).
//! Invariants: 100% safe Rust (`rustix`), gracefully degrades on FUSE/SMB mounts lacking `renameat2`/`fsync`.

use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;

const RENAME_LOCK_BACKOFF_MS: &[u64] = &[50, 100, 150];

pub(super) fn is_cross_device_error(err: &std::io::Error) -> bool {
    if err.kind() == ErrorKind::CrossesDevices {
        return true;
    }
    #[cfg(unix)]
    {
        err.raw_os_error() == Some(rustix::io::Errno::XDEV.raw_os_error())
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

pub(super) fn is_name_too_long_error(err: &std::io::Error) -> bool {
    if err.kind() == ErrorKind::InvalidFilename {
        return true;
    }
    #[cfg(unix)]
    {
        err.raw_os_error() == Some(rustix::io::Errno::NAMETOOLONG.raw_os_error())
    }
    #[cfg(not(unix))]
    {
        false
    }
}

pub(super) fn is_transient_rename_lock_error(err: &std::io::Error) -> bool {
    if matches!(
        err.kind(),
        ErrorKind::PermissionDenied | ErrorKind::ResourceBusy
    ) {
        return true;
    }
    #[cfg(unix)]
    {
        matches!(
            err.raw_os_error(),
            Some(code)
                if code == rustix::io::Errno::BUSY.raw_os_error()
                    || code == rustix::io::Errno::ACCESS.raw_os_error()
        )
    }
    #[cfg(windows)]
    {
        matches!(err.raw_os_error(), Some(5 | 32 | 33))
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

/// Opens an existing regular file for reading without following symbolic links at the leaf
/// (`O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK` on Unix), verifies `fstat` reports a regular
/// file, then clears `O_NONBLOCK` so callers get standard blocking regular-file semantics without
/// risking an indefinite hang on a FIFO.
///
/// Eliminates the TOCTOU window between `symlink_metadata` and `File::open`.
pub fn open_regular_file_nofollow(path: &Path) -> std::io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        use rustix::fs::{Mode, OFlags, fcntl_setfl, open};
        let fd = open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map_err(std::io::Error::from)?;
        let file = std::fs::File::from(fd);
        let meta = file.metadata()?;
        if !meta.file_type().is_file() {
            return Err(std::io::Error::new(
                ErrorKind::InvalidInput,
                format!("'{}' is not a regular file", path.display()),
            ));
        }
        fcntl_setfl(&file, OFlags::empty()).map_err(std::io::Error::from)?;
        Ok(file)
    }
    #[cfg(not(unix))]
    {
        let meta = std::fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(std::io::Error::new(
                ErrorKind::InvalidInput,
                format!("'{}' is not a regular non-symlink file", path.display()),
            ));
        }
        let file = std::fs::File::open(path)?;
        if !file.metadata()?.file_type().is_file() {
            return Err(std::io::Error::new(
                ErrorKind::InvalidInput,
                format!("'{}' is not a regular file", path.display()),
            ));
        }
        Ok(file)
    }
}

/// Flushes the parent directory of `path` to durable storage (`fsync` on `O_RDONLY | O_DIRECTORY`)
/// so a newly created or renamed directory entry survives sudden power loss.
///
/// Gracefully ignores `EINVAL`, `EROFS`, `EOPNOTSUPP`, and `EBADF` on filesystems (such as
/// some SMB/CIFS or FUSE mounts) that do not support syncing directory descriptors.
pub fn sync_parent_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use rustix::fs::{Mode, OFlags, fsync, open};
        let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
            return Ok(());
        };
        let dir_fd = match open(
            parent,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(
                rustix::io::Errno::INVAL
                | rustix::io::Errno::ROFS
                | rustix::io::Errno::OPNOTSUPP
                | rustix::io::Errno::ACCESS,
            ) => return Ok(()),
            Err(err) => return Err(std::io::Error::from(err)),
        };
        match fsync(&dir_fd) {
            Ok(()) => Ok(()),
            Err(
                rustix::io::Errno::INVAL
                | rustix::io::Errno::ROFS
                | rustix::io::Errno::OPNOTSUPP
                | rustix::io::Errno::BADF,
            ) => Ok(()),
            Err(err) => Err(std::io::Error::from(err)),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

/// Atomically renames `src` to `dest`, failing with `AlreadyExists` if `dest` already exists.
///
/// Uses Linux `renameat2(RENAME_NOREPLACE)` via `rustix` when supported by the filesystem,
/// falling back to a pre-check + `std::fs::rename` only if the kernel/FS reports `ENOSYS`,
/// `EINVAL`, or `EOPNOTSUPP` (e.g. older FUSE/network mounts).
pub fn rename_noreplace(src: &Path, dest: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        match rustix::fs::renameat_with(
            rustix::fs::CWD,
            src,
            rustix::fs::CWD,
            dest,
            rustix::fs::RenameFlags::NOREPLACE,
        ) {
            Ok(()) => return Ok(()),
            Err(
                rustix::io::Errno::NOSYS | rustix::io::Errno::INVAL | rustix::io::Errno::OPNOTSUPP,
            ) => {
                // Fall through to checked std::fs::rename on filesystems without renameat2 support.
            }
            Err(err) => return Err(std::io::Error::from(err)),
        }
    }

    if std::fs::symlink_metadata(dest).is_ok() {
        return Err(std::io::Error::new(
            ErrorKind::AlreadyExists,
            format!("destination '{}' already exists", dest.display()),
        ));
    }
    std::fs::rename(src, dest)
}

pub(crate) fn rename_noreplace_with_retry(src: &Path, dest: &Path) -> std::io::Result<()> {
    for &delay_ms in RENAME_LOCK_BACKOFF_MS {
        match rename_noreplace(src, dest) {
            Ok(()) => return Ok(()),
            Err(err) if is_transient_rename_lock_error(&err) => {
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            Err(err) => return Err(err),
        }
    }
    rename_noreplace(src, dest)
}

pub(crate) fn rename_with_retry(src: &Path, dest: &Path) -> std::io::Result<()> {
    for &delay_ms in RENAME_LOCK_BACKOFF_MS {
        match std::fs::rename(src, dest) {
            Ok(()) => return Ok(()),
            Err(err) if is_transient_rename_lock_error(&err) => {
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            Err(err) => return Err(err),
        }
    }
    std::fs::rename(src, dest)
}

#[cfg(target_os = "linux")]
pub(super) fn try_ficlone(src_file: &std::fs::File, dest_file: &std::fs::File) -> bool {
    rustix::fs::ioctl_ficlone(dest_file, src_file).is_ok()
}

#[cfg(not(target_os = "linux"))]
pub(super) fn try_ficlone(_src_file: &std::fs::File, _dest_file: &std::fs::File) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn transient_rename_lock_classifier_detects_ebusy_and_eacces() {
        let ebusy = std::io::Error::from_raw_os_error(rustix::io::Errno::BUSY.raw_os_error());
        let eacces = std::io::Error::from_raw_os_error(rustix::io::Errno::ACCESS.raw_os_error());
        let enoent = std::io::Error::from_raw_os_error(rustix::io::Errno::NOENT.raw_os_error());
        assert!(is_transient_rename_lock_error(&ebusy));
        assert!(is_transient_rename_lock_error(&eacces));
        assert!(!is_transient_rename_lock_error(&enoent));
    }

    #[test]
    fn rename_noreplace_refuses_to_overwrite_existing_destination() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src.mkv");
        let dst = tmp.path().join("dst.mkv");
        std::fs::write(&src, b"source").unwrap();
        std::fs::write(&dst, b"existing").unwrap();

        let err = rename_noreplace(&src, &dst).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&dst).unwrap(), b"existing");
        assert!(src.exists());

        let fresh = tmp.path().join("fresh.mkv");
        rename_noreplace(&src, &fresh).unwrap();
        assert!(!src.exists());
        assert_eq!(std::fs::read(&fresh).unwrap(), b"source");
    }

    #[cfg(unix)]
    #[test]
    fn open_regular_file_nofollow_rejects_symlinks_and_dirs_and_sync_parent_dir_succeeds() {
        use std::io::Read;

        let tmp = tempfile::tempdir().unwrap();
        let file_path = tmp.path().join("real.txt");
        let link_path = tmp.path().join("link.txt");
        std::fs::write(&file_path, b"hello").unwrap();
        std::os::unix::fs::symlink(&file_path, &link_path).unwrap();

        let mut f = open_regular_file_nofollow(&file_path).unwrap();
        let mut s = String::new();
        f.read_to_string(&mut s).unwrap();
        assert_eq!(s, "hello");

        let link_err = open_regular_file_nofollow(&link_path).unwrap_err();
        assert_eq!(
            link_err.raw_os_error(),
            Some(rustix::io::Errno::LOOP.raw_os_error())
        );

        assert!(open_regular_file_nofollow(tmp.path()).is_err());
        sync_parent_dir(&file_path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn open_regular_file_nofollow_and_apply_permissions_do_not_block_on_fifo() {
        let tmp = tempfile::tempdir().unwrap();
        let fifo = tmp.path().join("pipe.mkv");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("mkfifo command should be available on Unix");
        assert!(status.success(), "mkfifo failed: {status}");

        let err = open_regular_file_nofollow(&fifo).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
        // Must return immediately without hanging.
        super::super::permissions::apply_file_permissions(&fifo, Some(("755", "644")));
    }
}
