//! CLI maintenance subcommands, instance file locking, and terminal echo guards for `marquee`.
//!
//! Owns `run_healthcheck`, `export_openapi`, `run_recover_admin`, `run_rotate_key`,
//! `run_restore_db`, `InstanceLockGuard`, and `ensure_no_pending_db_restore`.
//! Does *not* own HTTP server startup or Axum routing (`main.rs`, `router/`).
//! Invariants: offline maintenance commands hold `CONFIG_DIR/.marquee.lock` and refuse to run
//! while a staged SQLite restore is pending; stdin passwords live inside `Zeroizing<String>`.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use secrecy::zeroize::Zeroizing;

use marquee_core::SecretKey;
use marquee_db::DbPools;

pub(super) fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn resolve_healthcheck_target(bind_raw: &str) -> Result<(SocketAddr, String)> {
    let parsed: SocketAddr = bind_raw
        .trim()
        .parse()
        .with_context(|| format!("Invalid MARQUEE_BIND socket address: '{bind_raw}'"))?;
    let target_ip = match parsed.ip() {
        IpAddr::V4(v4) if v4.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(v6) if v6.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        other => other,
    };
    let port = parsed.port();
    let target = SocketAddr::new(target_ip, port);
    let host_header = match target_ip {
        IpAddr::V4(v4) => format!("{v4}:{port}"),
        IpAddr::V6(v6) => format!("[{v6}]:{port}"),
    };
    Ok((target, host_header))
}

async fn probe_healthz(target: SocketAddr, host_header: &str, timeout: Duration) -> Result<()> {
    let req = format!(
        "GET /healthz HTTP/1.1\r\nHost: {host_header}\r\nConnection: close\r\nUser-Agent: marquee-healthcheck\r\n\r\n"
    );
    tokio::time::timeout(timeout, async {
        let mut stream = tokio::net::TcpStream::connect(target)
            .await
            .with_context(|| format!("Failed to connect to {target}"))?;
        stream
            .write_all(req.as_bytes())
            .await
            .context("Failed to send healthcheck HTTP request")?;
        stream
            .flush()
            .await
            .context("Failed to flush healthcheck HTTP request")?;

        let mut reader = BufReader::new(stream.take(4096));
        let mut status_line = String::new();
        let n = reader
            .read_line(&mut status_line)
            .await
            .context("Failed to read healthcheck HTTP response")?;
        if n == 0 {
            bail!("Healthcheck received empty response from {target}");
        }
        let trimmed = status_line.trim();
        let mut parts = trimmed.split_ascii_whitespace();
        let proto = parts.next().unwrap_or_default();
        let code = parts.next().unwrap_or_default();
        if proto.starts_with("HTTP/") && code == "200" {
            Ok(())
        } else {
            bail!("Healthcheck failed with status line: '{trimmed}'")
        }
    })
    .await
    .context("Healthcheck timed out")?
}

pub(super) async fn run_healthcheck() -> Result<()> {
    let bind_raw = non_empty_env("MARQUEE_BIND").unwrap_or_else(|| "0.0.0.0:9898".to_string());
    let (target, host_header) = resolve_healthcheck_target(&bind_raw)?;
    probe_healthz(target, &host_header, Duration::from_secs(4)).await
}

pub(super) fn export_openapi(output: Option<PathBuf>) -> Result<()> {
    let doc = marquee_server::openapi_document();
    let json = serde_json::to_string_pretty(&doc).context("Failed to serialize OpenAPI document")?;
    match output {
        Some(path) => std::fs::write(&path, json)
            .with_context(|| format!("Failed to write {}", path.display()))?,
        None => println!("{json}"),
    }
    Ok(())
}

struct TerminalEchoGuard {
    #[cfg(unix)]
    original: rustix::termios::Termios,
    restored: bool,
}

impl TerminalEchoGuard {
    #[cfg(unix)]
    fn disable_for_stdin() -> Result<Self> {
        use rustix::termios::{LocalModes, OptionalActions, tcgetattr, tcsetattr};

        let stdin = std::io::stdin();
        let original = tcgetattr(&stdin).context(
            "Unable to query terminal attributes via termios; re-run with `--password-stdin` to avoid echoing the password",
        )?;
        let mut no_echo = original.clone();
        no_echo.local_modes.remove(LocalModes::ECHO);
        tcsetattr(&stdin, OptionalActions::Now, &no_echo).context(
            "Unable to suppress terminal echo via termios; re-run with `--password-stdin` to avoid echoing the password",
        )?;
        Ok(Self {
            original,
            restored: false,
        })
    }

    #[cfg(not(unix))]
    fn disable_for_stdin() -> Result<Self> {
        anyhow::bail!(
            "Interactive password echo suppression is unavailable on this platform; re-run with `--password-stdin`"
        );
    }

    fn restore(&mut self) {
        if !self.restored {
            self.restored = true;
            #[cfg(unix)]
            {
                let stdin = std::io::stdin();
                let _ = rustix::termios::tcsetattr(
                    &stdin,
                    rustix::termios::OptionalActions::Now,
                    &self.original,
                );
            }
        }
    }
}

impl Drop for TerminalEchoGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

/// Exclusive advisory file lock held on `CONFIG_DIR/.marquee.lock` for the lifetime of a
/// running `marquee serve` process (and offline maintenance commands like `recover-admin` /
/// `rotate-key`) so two instances cannot concurrently mutate the same `CONFIG_DIR` or SQLite DB.
pub(super) struct InstanceLockGuard {
    _file: std::fs::File,
}

impl InstanceLockGuard {
    pub(super) fn acquire(config_dir: &Path, command_label: &str) -> Result<Option<Self>> {
        if config_dir
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            bail!(
                "CONFIG_DIR must not contain parent-directory ('..') components: {}",
                config_dir.display()
            );
        }
        if let Ok(meta) = std::fs::symlink_metadata(config_dir)
            && meta.file_type().is_symlink()
        {
            bail!(
                "CONFIG_DIR must not be a symbolic link: {}",
                config_dir.display()
            );
        }
        std::fs::create_dir_all(config_dir)
            .with_context(|| format!("Failed to create CONFIG_DIR at {}", config_dir.display()))?;
        let lock_path = config_dir.join(".marquee.lock");

        let file = open_lock_file_nofollow(&lock_path)
            .with_context(|| format!("Failed to open instance lock {}", lock_path.display()))?;

        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(std::fs::TryLockError::WouldBlock) => {
                bail!(
                    "Another Marquee process is already running against CONFIG_DIR '{}' (lock held on {}). Stop the running instance before executing `{command_label}`.",
                    config_dir.display(),
                    lock_path.display()
                );
            }
            Err(std::fs::TryLockError::Error(err))
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::Unsupported | std::io::ErrorKind::PermissionDenied
                ) =>
            {
                tracing::warn!(
                    path = %lock_path.display(),
                    error = %err,
                    "advisory file locking unavailable on CONFIG_DIR filesystem; continuing without instance lock"
                );
                Ok(None)
            }
            Err(std::fs::TryLockError::Error(err)) => {
                Err(err).with_context(|| format!("Failed to lock {}", lock_path.display()))
            }
        }
    }
}

fn open_lock_file_nofollow(lock_path: &Path) -> std::io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        use rustix::fs::{Mode, OFlags, open};
        let fd = open(
            lock_path,
            OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(std::io::Error::from)?;
        let file = std::fs::File::from(fd);
        let meta = file.metadata()?;
        if !meta.file_type().is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "instance lock path is not a regular file",
            ));
        }
        Ok(file)
    }
    #[cfg(not(unix))]
    {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)
    }
}

fn ensure_no_pending_db_restore(config_dir: &Path, command_label: &str) -> Result<()> {
    let pending_restore_path = config_dir.join(marquee_core::PENDING_DB_RESTORE_FILENAME);
    if std::fs::symlink_metadata(&pending_restore_path).is_ok() {
        bail!(
            "A staged SQLite database restore ({}) is pending in '{}'. Start `marquee serve` to apply it or remove/cancel the staged restore before running `{command_label}`.",
            marquee_core::PENDING_DB_RESTORE_FILENAME,
            config_dir.display()
        );
    }
    Ok(())
}

pub(super) async fn run_recover_admin(username: &str, password_stdin: bool) -> Result<()> {
    use std::io::{IsTerminal, Write};

    let config_dir = non_empty_env("CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("./config"));
    let _instance_lock = InstanceLockGuard::acquire(&config_dir, "marquee recover-admin")?;
    ensure_no_pending_db_restore(&config_dir, "marquee recover-admin")?;
    let database_url = match non_empty_env("DATABASE_URL") {
        Some(url) => url,
        None => {
            let db_path = config_dir.join("marquee.sqlite");
            if !db_path.is_file() {
                anyhow::bail!(
                    "Database file '{}' does not exist. Set CONFIG_DIR or DATABASE_URL to point at your existing Marquee installation.",
                    db_path.display()
                );
            }
            marquee_db::pools::sqlite_url_for_path(&db_path)
        }
    };

    let password = if password_stdin {
        let mut line = Zeroizing::new(String::new());
        std::io::stdin()
            .read_line(&mut line)
            .context("Failed to read new password from stdin")?;
        Zeroizing::new(line.trim_end_matches(&['\r', '\n'][..]).to_string())
    } else {
        if !std::io::stdin().is_terminal() {
            anyhow::bail!(
                "Stdin is not an interactive terminal; pass `--password-stdin` to supply the password via pipe"
            );
        }
        let mut echo_guard = TerminalEchoGuard::disable_for_stdin()?;
        eprint!("Enter new password for Admin user '{username}' (min 8 characters): ");
        let _ = std::io::stderr().flush();
        let mut line = Zeroizing::new(String::new());
        let read_res = std::io::stdin().read_line(&mut line);
        echo_guard.restore();
        eprintln!();
        read_res.context("Failed to read new password from stdin")?;
        Zeroizing::new(line.trim_end_matches(&['\r', '\n'][..]).to_string())
    };

    // Connect directly to the existing database without creating a new secret.key or full runtime.
    let db = DbPools::connect_and_migrate(&database_url).await?;
    let auth = marquee_core::AuthService::new(db.clone());
    let uid = auth
        .recover_admin_password(username, &password)
        .await
        .context("Admin recovery failed")?;
    db.close_gracefully().await;
    eprintln!(
        "Recovered Admin user '{username}' (id={uid}): password updated, account enabled, local authentication enabled, and all prior sessions, API keys, and calendar tokens revoked."
    );
    eprintln!(
        "Note: if `marquee serve` is currently running, restart it so in-memory auth settings and session caches are flushed immediately."
    );
    Ok(())
}

pub(super) async fn run_rotate_key() -> Result<()> {
    let config_dir = non_empty_env("CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("./config"));
    let _instance_lock = InstanceLockGuard::acquire(&config_dir, "marquee rotate-key")?;
    ensure_no_pending_db_restore(&config_dir, "marquee rotate-key")?;
    let database_url = match non_empty_env("DATABASE_URL") {
        Some(url) => url,
        None => {
            let db_path = config_dir.join("marquee.sqlite");
            if !db_path.is_file() {
                bail!(
                    "Database file '{}' does not exist. Set CONFIG_DIR or DATABASE_URL.",
                    db_path.display()
                );
            }
            marquee_db::pools::sqlite_url_for_path(&db_path)
        }
    };
    let prev_raw = non_empty_env("MARQUEE_PREVIOUS_SECRET_KEY").ok_or_else(|| {
        anyhow::anyhow!(
            "MARQUEE_PREVIOUS_SECRET_KEY must be set to the old 32-byte key before running `marquee rotate-key`"
        )
    })?;
    let old_key = SecretKey::parse_env_value(&prev_raw, "MARQUEE_PREVIOUS_SECRET_KEY")?;
    let new_env = non_empty_env("MARQUEE_SECRET_KEY");
    let new_key = SecretKey::load_or_create(new_env.as_deref(), &config_dir)?;

    let db = DbPools::connect_and_migrate(&database_url).await?;
    let summary = marquee_core::rotate_database_secret_key(&db, &old_key, &new_key)
        .await
        .context("Secret key rotation failed (transaction rolled back cleanly)")?;
    db.close_gracefully().await;
    eprintln!(
        "Secret key rotation succeeded: re-encrypted {} row(s) (settings={}, indexers={}, download_clients={}, pending_delayed_grabs={}, media_servers={}, notification_channels={}, user_identities={}, user_watchlist_links={}, user_invites={}, import_lists={}, user_calendar_tokens={}).",
        summary.total(),
        summary.settings,
        summary.indexers,
        summary.download_clients,
        summary.pending_delayed_grabs,
        summary.media_servers,
        summary.notification_channels,
        summary.user_identities,
        summary.user_watchlist_links,
        summary.user_invites,
        summary.import_lists,
        summary.user_calendar_tokens,
    );
    eprintln!(
        "You may now remove MARQUEE_PREVIOUS_SECRET_KEY and start `marquee serve` with the new key."
    );
    Ok(())
}

pub(super) async fn run_restore_db(snapshot_path: &Path) -> Result<()> {
    let config_dir = non_empty_env("CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("./config"));
    let _instance_lock = InstanceLockGuard::acquire(&config_dir, "marquee restore-db")?;
    let database_url = non_empty_env("DATABASE_URL").unwrap_or_else(|| {
        let db_path = config_dir.join("marquee.sqlite");
        marquee_db::pools::sqlite_url_for_path(&db_path)
    });
    let backup_dir = config_dir.join("backups");

    let summary = marquee_core::restore_sqlite_database_offline(
        &config_dir,
        &backup_dir,
        &database_url,
        snapshot_path,
    )
    .await
    .context("Offline SQLite database restore failed")?;

    // Run migrations cleanly on the restored DB so the restored schema matches this binary.
    let db = DbPools::connect_and_migrate(&database_url)
        .await
        .context("Failed opening/migrating restored SQLite database")?;
    db.close_gracefully().await;

    if let Some(ref pre_restore) = summary.pre_restore_backup_path {
        eprintln!(
            "Saved pre-restore safety backup to '{}'.",
            pre_restore.display()
        );
    }
    eprintln!(
        "Restored SQLite database from '{}' to '{}'. You may now start `marquee serve`.",
        snapshot_path.display(),
        summary.live_db_path.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_healthcheck_target_maps_unspecified_and_preserves_explicit_binds() {
        let (addr, host) = resolve_healthcheck_target("0.0.0.0:9898").unwrap();
        assert_eq!(addr, "127.0.0.1:9898".parse::<SocketAddr>().unwrap());
        assert_eq!(host, "127.0.0.1:9898");

        let (addr, host) = resolve_healthcheck_target("[::]:9898").unwrap();
        assert_eq!(addr, "[::1]:9898".parse::<SocketAddr>().unwrap());
        assert_eq!(host, "[::1]:9898");

        let (addr, host) = resolve_healthcheck_target("[::1]:8080").unwrap();
        assert_eq!(addr, "[::1]:8080".parse::<SocketAddr>().unwrap());
        assert_eq!(host, "[::1]:8080");

        let (addr, host) = resolve_healthcheck_target("192.168.1.50:9000").unwrap();
        assert_eq!(addr, "192.168.1.50:9000".parse::<SocketAddr>().unwrap());
        assert_eq!(host, "192.168.1.50:9000");

        let (addr, host) = resolve_healthcheck_target("[fd00::42]:9898").unwrap();
        assert_eq!(addr, "[fd00::42]:9898".parse::<SocketAddr>().unwrap());
        assert_eq!(host, "[fd00::42]:9898");

        assert!(resolve_healthcheck_target("not-a-socket-addr").is_err());
    }

    #[tokio::test]
    async fn probe_healthz_accepts_200_and_rejects_503() {
        // 1. 200 OK succeeds.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 512];
            let _ = sock.read(&mut buf).await;
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .await;
        });
        probe_healthz(addr, &addr.to_string(), Duration::from_secs(2))
            .await
            .unwrap();
        server.await.unwrap();

        // 2. 503 fails.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 512];
            let _ = sock.read(&mut buf).await;
            let _ = sock
                .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n")
                .await;
        });
        assert!(
            probe_healthz(addr, &addr.to_string(), Duration::from_secs(2))
                .await
                .is_err()
        );
        server.await.unwrap();
    }

    #[test]
    fn instance_lock_prevents_concurrent_acquire_and_releases_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let first = InstanceLockGuard::acquire(dir.path(), "marquee serve")
            .expect("first lock acquire should succeed");
        assert!(first.is_some());

        let err = InstanceLockGuard::acquire(dir.path(), "marquee rotate-key")
            .err()
            .expect("second lock acquire while first is held must fail");
        assert!(
            err.to_string()
                .contains("Another Marquee process is already running"),
            "unexpected error: {err}"
        );

        drop(first);
        let second = InstanceLockGuard::acquire(dir.path(), "marquee rotate-key")
            .expect("lock acquire after drop should succeed");
        assert!(second.is_some());
    }

    #[test]
    fn ensure_no_pending_db_restore_blocks_offline_commands_when_pending_exists() {
        let dir = tempfile::tempdir().unwrap();
        assert!(ensure_no_pending_db_restore(dir.path(), "marquee rotate-key").is_ok());

        let pending = dir.path().join(marquee_core::PENDING_DB_RESTORE_FILENAME);
        std::fs::write(&pending, b"SQLite format 3\0").unwrap();
        for cmd in ["marquee rotate-key", "marquee recover-admin"] {
            let err = ensure_no_pending_db_restore(dir.path(), cmd)
                .expect_err("offline command must refuse when staged restore is pending");
            let msg = err.to_string();
            assert!(msg.contains("staged SQLite database restore"));
            assert!(msg.contains(cmd), "expected command name in error: {msg}");
        }
    }
}
