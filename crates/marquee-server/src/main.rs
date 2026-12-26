//! Binary entry point and CLI dispatcher for Marquee v2.
//!
//! Owns `clap` subcommands (`serve`, `healthcheck`, `openapi`, `recover-admin`, `rotate-key`,
//! `restore-db`), database/runtime bootstrap, startup staged-DB swap, graceful signal shutdown,
//! and Axum TCP listener binding.
//! Delegates domain services, background jobs, and recovery mutations to `marquee-core` and `marquee-db`.

#![forbid(unsafe_code)]

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use std::future::IntoFuture;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

use marquee_core::{AppRuntime, JobEngine, OutboxDispatcher, SecretKey};
use marquee_db::DbPools;
use marquee_integrations::HttpClientFactory;
use marquee_server::{ProxyConfig, build_router};

#[derive(Debug, Parser)]
#[command(
    name = "marquee",
    version,
    about = "Marquee v2.0 — Self-contained media management platform"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Start the Marquee HTTP server (default)
    Serve,
    /// Probe the local Marquee `/healthz` endpoint (exits 0 on HTTP 200, 1 otherwise)
    Healthcheck,
    /// Print the `/api/v1` OpenAPI 3.1 document (used for `ui/src/api/schema.d.ts` codegen)
    Openapi {
        /// Write to this file instead of stdout
        #[arg(long, short)]
        output: Option<PathBuf>,
    },
    /// Emergency out-of-band recovery: reset an Admin user's password, re-enable the account,
    /// re-enable local authentication, and revoke all existing sessions and API keys (IAM-08).
    RecoverAdmin {
        /// Admin username to recover (case-insensitive)
        #[arg(long)]
        username: String,
        /// Read the new password from stdin (single line) instead of interactive prompt
        #[arg(long)]
        password_stdin: bool,
    },
    /// Offline secret key rotation: re-encrypt every AEAD-encrypted database column from
    /// `MARQUEE_PREVIOUS_SECRET_KEY` onto the active `MARQUEE_SECRET_KEY` (or `CONFIG_DIR/secret.key`).
    RotateKey,
    /// Offline SQLite database restore: validate a `.sqlite` snapshot, back up the current live
    /// database into `CONFIG_DIR/backups`, remove stale WAL/SHM sidecars, and swap cleanly.
    RestoreDb {
        /// Path to the SQLite database snapshot file to restore
        snapshot_path: PathBuf,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command.unwrap_or(Commands::Serve) {
        Commands::Serve => run_server().await,
        Commands::Healthcheck => run_healthcheck().await,
        Commands::Openapi { output } => export_openapi(output),
        Commands::RecoverAdmin {
            username,
            password_stdin,
        } => run_recover_admin(&username, password_stdin).await,
        Commands::RotateKey => run_rotate_key().await,
        Commands::RestoreDb { snapshot_path } => run_restore_db(&snapshot_path).await,
    }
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

async fn run_healthcheck() -> Result<()> {
    let bind_raw = std::env::var("MARQUEE_BIND")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "0.0.0.0:9898".to_string());
    let (target, host_header) = resolve_healthcheck_target(&bind_raw)?;
    probe_healthz(target, &host_header, Duration::from_secs(4)).await
}

fn export_openapi(output: Option<PathBuf>) -> Result<()> {
    let doc = marquee_server::openapi_document();
    let json = serde_json::to_string_pretty(&doc).context("Failed to serialize OpenAPI document")?;
    match output {
        Some(path) => std::fs::write(&path, json)
            .with_context(|| format!("Failed to write {}", path.display()))?,
        None => println!("{json}"),
    }
    Ok(())
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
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
struct InstanceLockGuard {
    _file: std::fs::File,
}

impl InstanceLockGuard {
    fn acquire(config_dir: &Path, command_label: &str) -> Result<Option<Self>> {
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

async fn run_recover_admin(username: &str, password_stdin: bool) -> Result<()> {
    use std::io::{IsTerminal, Write};

    let config_dir = non_empty_env("CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("./config"));
    let _instance_lock = InstanceLockGuard::acquire(&config_dir, "marquee recover-admin")?;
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
        let mut line = String::new();
        std::io::stdin()
            .read_line(&mut line)
            .context("Failed to read new password from stdin")?;
        line.trim_end_matches(&['\r', '\n'][..]).to_string()
    } else {
        if !std::io::stdin().is_terminal() {
            anyhow::bail!(
                "Stdin is not an interactive terminal; pass `--password-stdin` to supply the password via pipe"
            );
        }
        let mut echo_guard = TerminalEchoGuard::disable_for_stdin()?;
        eprint!("Enter new password for Admin user '{username}' (min 8 characters): ");
        let _ = std::io::stderr().flush();
        let mut line = String::new();
        let read_res = std::io::stdin().read_line(&mut line);
        echo_guard.restore();
        eprintln!();
        read_res.context("Failed to read new password from stdin")?;
        line.trim_end_matches(&['\r', '\n'][..]).to_string()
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

fn ensure_no_pending_db_restore(config_dir: &Path) -> Result<()> {
    let pending_restore_path = config_dir.join(marquee_core::PENDING_DB_RESTORE_FILENAME);
    if std::fs::symlink_metadata(&pending_restore_path).is_ok() {
        bail!(
            "A staged SQLite database restore ({}) is pending in '{}'. Start `marquee serve` to apply it or remove/cancel the staged restore before running `marquee rotate-key`.",
            marquee_core::PENDING_DB_RESTORE_FILENAME,
            config_dir.display()
        );
    }
    Ok(())
}

async fn run_rotate_key() -> Result<()> {
    let config_dir = non_empty_env("CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("./config"));
    let _instance_lock = InstanceLockGuard::acquire(&config_dir, "marquee rotate-key")?;
    ensure_no_pending_db_restore(&config_dir)?;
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

async fn run_restore_db(snapshot_path: &Path) -> Result<()> {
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

async fn run_server() -> Result<()> {
    let config_dir = non_empty_env("CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("./config"));
    let _instance_lock = InstanceLockGuard::acquire(&config_dir, "marquee serve")?;
    let log_dir = config_dir.join("logs");
    let _log_guard = marquee_server::logging::init_file_logging(&log_dir, "info")?;

    let database_url = non_empty_env("DATABASE_URL").unwrap_or_else(|| {
        let db_path = config_dir.join("marquee.sqlite");
        marquee_db::pools::sqlite_url_for_path(&db_path)
    });
    let backup_dir = config_dir.join("backups");
    if let Some(applied) = marquee_core::apply_staged_database_restore_if_pending(
        &config_dir,
        &backup_dir,
        &database_url,
    )
    .await
    .context("Failed applying staged SQLite database restore on startup")?
    {
        tracing::warn!(
            source_filename = applied.source_filename.as_deref().unwrap_or("unknown"),
            staged_at = applied.staged_at.map(|t| t.to_rfc3339()).as_deref().unwrap_or("unknown"),
            live_db_path = %applied.live_db_path.display(),
            pre_restore_backup = applied
                .pre_restore_backup_path
                .as_ref()
                .map(|p| p.display().to_string())
                .as_deref()
                .unwrap_or("none"),
            "APPLIED STAGED SQLITE DATABASE RESTORE ON STARTUP; continuing boot and running pending migrations"
        );
    }
    let bind_addr: SocketAddr = non_empty_env("MARQUEE_BIND")
        .unwrap_or_else(|| "0.0.0.0:9898".to_string())
        .parse()
        .context("Invalid MARQUEE_BIND socket address")?;
    let secret_env = non_empty_env("MARQUEE_SECRET_KEY");
    let prev_secret_env = non_empty_env("MARQUEE_PREVIOUS_SECRET_KEY");

    let secret_key = Arc::new(
        SecretKey::load_or_create(secret_env.as_deref(), &config_dir)?
            .with_previous_env(prev_secret_env.as_deref())?,
    );
    if secret_key.has_previous() {
        tracing::info!(
            "MARQUEE_PREVIOUS_SECRET_KEY configured as fallback decryption key; run `marquee rotate-key` to re-encrypt stored secrets onto the primary key"
        );
    }
    let db = marquee_core::connect_migrate_and_bootstrap(&database_url).await?;
    let metadata_relay_url = marquee_core::settings::resolve_metadata_relay_url_from_env();
    let metadata_relay_token = marquee_core::settings::resolve_metadata_relay_token_from_env();
    let redacted_relay = metadata_relay_url
        .as_deref()
        .map(marquee_integrations::http::redact_url_secrets);
    tracing::info!(
        relay_enabled = metadata_relay_url.is_some(),
        relay_url = redacted_relay.as_deref().unwrap_or("disabled"),
        relay_auth_configured = metadata_relay_token.is_some(),
        "initialized metadata relay configuration"
    );
    let runtime = Arc::new(AppRuntime::with_options_and_relay_auth(
        db,
        secret_key.clone(),
        secret_key.source,
        HttpClientFactory::from_config_dir(&config_dir),
        config_dir.clone(),
        metadata_relay_url,
        metadata_relay_token,
    ));

    // Load persisted General Settings once at startup to apply log_level and reverse-proxy config.
    let persisted_general = match runtime.settings.get_general_saved().await {
        Ok(val) => val,
        Err(err) => {
            tracing::warn!(
                error = %err,
                "failed loading saved general settings on startup; falling back to environment defaults"
            );
            None
        }
    };
    if !marquee_server::logging::is_rust_log_overridden()
        && let Some(ref general) = persisted_general
    {
        marquee_server::logging::apply_log_level(&general.log_level);
    }

    let listener = tokio::net::TcpListener::bind(bind_addr)
        .await
        .with_context(|| format!("Failed to bind to {bind_addr}"))?;

    let _ = runtime.jobs.recover_all_in_flight_on_startup().await?;
    let _ = runtime.outbox.recover_all_in_flight_on_startup().await?;
    if let Err(err) = runtime
        .import_lists
        .migrate_legacy_watchlist_links_if_needed()
        .await
    {
        tracing::warn!(
            error = %err,
            "failed migrating legacy watchlist links into personal import lists"
        );
    }
    JobEngine::spawn_workers(runtime.clone());
    OutboxDispatcher::spawn_loop(runtime.clone(), runtime.default_outbox_handler());
    marquee_core::ArtworkService::spawn_worker(runtime.clone());

    let proxy = ProxyConfig::from_env_and_general(persisted_general.as_ref());
    let app = build_router(runtime.clone(), proxy);

    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        addr = %bind_addr,
        log_dir = %log_dir.display(),
        "marquee v2 listening"
    );

    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let shutdown_token = runtime.shutdown.clone();
    let mut serve_fut = std::pin::pin!(
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            // Cancel runtime immediately so long-lived SSE connections terminate and unblock serve drain.
            shutdown_token.cancel();
            let _ = shutdown_tx.send(());
        })
        .into_future()
    );

    let mut background_drained = false;
    tokio::select! {
        res = &mut serve_fut => {
            res.context("HTTP server exited with error")?;
        }
        _ = shutdown_rx => {
            // Overlap HTTP graceful drain and background task drain inside a single bounded
            // shutdown window (<= 12s, well inside Docker's 20s stop_grace_period).
            runtime.tasks.close();
            tracing::info!(
                "shutdown signal received; draining active HTTP connections and background tasks in parallel (max 12s)"
            );
            let (http_res, tasks_res) = tokio::join!(
                tokio::time::timeout(Duration::from_secs(6), &mut serve_fut),
                tokio::time::timeout(Duration::from_secs(12), runtime.tasks.wait()),
            );
            match http_res {
                Ok(res) => {
                    res.context("HTTP server exited with error during drain")?;
                }
                Err(_) => {
                    tracing::warn!(
                        "HTTP graceful drain timeout (6s) elapsed with active client connections"
                    );
                }
            }
            if !tasks_res.is_ok() {
                tracing::warn!(
                    "graceful shutdown drain timeout (12s) elapsed with active background tasks"
                );
            }
            // Do not run a second 10s drain after the 12s signal drain; stay inside Docker's
            // 20s stop_grace_period so SQLite WAL TRUNCATE runs before SIGKILL.
            background_drained = true;
        }
    }

    if !background_drained {
        let drained = runtime.shutdown_gracefully(Duration::from_secs(10)).await;
        if !drained {
            tracing::warn!("graceful shutdown drain timeout elapsed with active background tasks");
        }
    }
    runtime.db.close_gracefully().await;
    tracing::info!("marquee v2 shut down cleanly");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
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
            err.to_string().contains("Another Marquee process is already running"),
            "unexpected error: {err}"
        );

        drop(first);
        let second = InstanceLockGuard::acquire(dir.path(), "marquee rotate-key")
            .expect("lock acquire after drop should succeed");
        assert!(second.is_some());
    }

    #[test]
    fn ensure_no_pending_db_restore_blocks_key_rotation_when_pending_exists() {
        let dir = tempfile::tempdir().unwrap();
        assert!(ensure_no_pending_db_restore(dir.path()).is_ok());

        let pending = dir.path().join(marquee_core::PENDING_DB_RESTORE_FILENAME);
        std::fs::write(&pending, b"SQLite format 3\0").unwrap();
        let err = ensure_no_pending_db_restore(dir.path())
            .expect_err("rotate-key must refuse when staged restore is pending");
        assert!(err.to_string().contains("staged SQLite database restore"));
    }
}
