//! Binary entry point and HTTP server lifecycle for Marquee v2.
//!
//! Owns `clap` subcommand dispatch (`serve`, `healthcheck`, `openapi`, `recover-admin`,
//! `rotate-key`, `restore-db`), database/runtime bootstrap, startup staged-DB swap, graceful
//! signal shutdown, and Axum TCP listener binding.
//! Delegates CLI maintenance subcommands to `cli` and domain services to `marquee-core`.

#![forbid(unsafe_code)]

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod cli;

use std::future::IntoFuture;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use marquee_core::{AppRuntime, JobEngine, OutboxDispatcher, SecretKey};
use marquee_integrations::HttpClientFactory;
use marquee_server::{ProxyConfig, build_router};

use self::cli::{
    InstanceLockGuard, export_openapi, non_empty_env, run_healthcheck, run_recover_admin,
    run_restore_db, run_rotate_key,
};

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
    let push_relay_url =
        marquee_core::settings::resolve_push_relay_url_from_env(metadata_relay_url.as_deref());
    let push_relay_token = marquee_core::settings::resolve_push_relay_token_from_env(
        push_relay_url.as_deref(),
        metadata_relay_url.as_deref(),
        metadata_relay_token.as_ref(),
    );
    let redacted_relay = metadata_relay_url
        .as_deref()
        .map(marquee_integrations::http::redact_url_secrets);
    let redacted_push_relay = push_relay_url
        .as_deref()
        .map(marquee_integrations::http::redact_url_secrets);
    tracing::info!(
        relay_enabled = metadata_relay_url.is_some(),
        relay_url = redacted_relay.as_deref().unwrap_or("disabled"),
        relay_auth_configured = metadata_relay_token.is_some(),
        push_relay_enabled = push_relay_url.is_some(),
        push_relay_url = redacted_push_relay.as_deref().unwrap_or("disabled"),
        push_relay_auth_configured = push_relay_token.is_some(),
        "initialized metadata and mobile push relay configuration"
    );
    let runtime = Arc::new(AppRuntime::with_options_and_relays(
        db,
        secret_key.clone(),
        secret_key.source,
        HttpClientFactory::from_config_dir(&config_dir),
        config_dir.clone(),
        metadata_relay_url,
        metadata_relay_token,
        push_relay_url,
        push_relay_token,
        true,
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
    let mut serve_err: Option<anyhow::Error> = None;
    tokio::select! {
        res = &mut serve_fut => {
            if let Err(err) = res {
                serve_err = Some(err).context("HTTP server exited with error").err();
            }
        }
        _ = shutdown_rx => {
            // Keep a tracker token alive until HTTP graceful drain finishes so background tasks
            // spawned by in-flight HTTP handlers (e.g., audit logging) cannot race past `wait()`.
            let http_drain_token = runtime.tasks.token();
            runtime.tasks.close();
            tracing::info!(
                "shutdown signal received; draining active HTTP connections and background tasks in parallel (max 12s)"
            );
            let http_drain_fut = async {
                let res = tokio::time::timeout(Duration::from_secs(6), &mut serve_fut).await;
                drop(http_drain_token);
                res
            };
            let (http_res, tasks_res) = tokio::join!(
                http_drain_fut,
                tokio::time::timeout(Duration::from_secs(12), runtime.tasks.wait()),
            );
            match http_res {
                Ok(Err(err)) => {
                    serve_err = Some(err).context("HTTP server exited with error during drain").err();
                }
                Ok(Ok(())) => {}
                Err(_) => {
                    tracing::warn!(
                        "HTTP graceful drain timeout (6s) elapsed with active client connections"
                    );
                }
            }
            if tasks_res.is_err() {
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
    if let Some(err) = serve_err {
        return Err(err);
    }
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
