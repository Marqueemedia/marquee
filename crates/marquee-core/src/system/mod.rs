//! System status, health diagnostics, storage topology checks, disk space, and filesystem browsing.
//!
//! Owns `SystemService` and read-only system probes (`status`, `health`, `diagnostics`, `disk_space`,
//! `browse_fs`). Does *not* own backup/restore/key-rotation (`system::backups`) or log file reading
//! (`system::logs`).
//! Invariants: DB checks use `ReadDb`; blocking filesystem/process probes run via `spawn_blocking`
//! or bounded caches with zero process-global state.

mod backups;
mod changelog;
mod logs;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use sea_orm::{ColumnTrait, DatabaseBackend, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::sync::RwLock;

use marquee_db::{
    DbPools,
    entities::{
        download_clients, indexers, jobs, libraries, media_files, media_items, media_servers,
        outbox_events, remote_path_mappings, root_folders, sessions, tracked_downloads,
        version_targets,
    },
};
use marquee_domain::{DownloadClientType, DownloadProtocol, JobState, OutboxState};
use marquee_integrations::downloads::{
    RemotePathMappingRule, apply_remote_path_mappings, client_protocol, is_blackhole,
    remote_path_mapping_matches_client, supports_relocate,
};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::mediainfo::ffprobe_available;

use crate::acquisition::cdh::relocate_base_dir;
use crate::config_store::ConfigStore;
use crate::crypto::SecretKeySource;
use crate::error::CoreError;
use crate::media_fs::{OUTBOX_TOPIC_NOTIFICATION_DISPATCH, load_media_management_config};
use crate::outbox::{OutboxDispatcher, OutboxEventInput};
use crate::settings::SettingsService;

pub use self::backups::{
    BackupEntryView, BackupPolicy, BackupRestoreSummary, ConfigBackupJobHandler,
    JOB_CONFIG_BACKUP, KeyRotationSummary, SettingDescriptor, find_setting_descriptor,
    rotate_database_secret_key, setting_descriptors,
};
pub use self::changelog::{ChangelogEntry, embedded_changelog};
pub use self::logs::{LogFileView, LogTailView};

const MAX_FS_BROWSE_ENTRIES: usize = 2_000;
const FFPROBE_CACHE_TTL: Duration = Duration::from_secs(60);
const UPDATE_CHECK_CACHE_TTL: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemStatusView {
    pub version: String,
    pub git_sha: Option<String>,
    pub git_branch: Option<String>,
    pub os: String,
    pub arch: String,
    pub database_backend: String,
    pub started_at: DateTime<Utc>,
    pub uptime_seconds: i64,
    pub ffprobe_available: bool,
    pub secret_key_source: String,
    pub config_dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateCheckView {
    pub branch: String,
    pub current_version: String,
    pub current_sha: Option<String>,
    pub latest_version: Option<String>,
    pub latest_sha: Option<String>,
    pub latest_commit_message: Option<String>,
    pub latest_commit_date: Option<DateTime<Utc>>,
    pub commit_url: Option<String>,
    pub latest_changelog: Option<ChangelogEntry>,
    pub update_available: bool,
    pub checked_at: DateTime<Utc>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HealthSeverity {
    Ok,
    Warning,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthCheckItem {
    pub source: String,
    pub severity: HealthSeverity,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskSpaceView {
    pub path: String,
    pub label: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub used_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemDiagnosticsView {
    pub database_backend: String,
    pub libraries: u64,
    pub media_items: u64,
    pub version_targets: u64,
    pub media_files: u64,
    pub download_clients: u64,
    pub indexers: u64,
    pub tracked_downloads: u64,
    pub active_sessions: u64,
    pub jobs_queued: u64,
    pub jobs_running: u64,
    pub jobs_failed: u64,
    pub outbox_pending: u64,
    pub outbox_dead: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FsEntryView {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size_bytes: Option<u64>,
    pub modified_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FsBrowseResult {
    pub path: String,
    pub parent: Option<String>,
    pub entries: Vec<FsEntryView>,
}

const MAX_UPDATE_CACHE_ENTRIES: usize = 16;

#[derive(Clone)]
struct CachedUpdateCheck {
    view: UpdateCheckView,
    etag: Option<String>,
    checked_at: Instant,
}

#[derive(Clone)]
pub struct SystemService {
    db: DbPools,
    config: ConfigStore,
    settings: SettingsService,
    started_at: DateTime<Utc>,
    secret_key_source: SecretKeySource,
    data_dir: PathBuf,
    backup_dir: PathBuf,
    log_dir: PathBuf,
    http_factory: marquee_integrations::HttpClientFactory,
    ffprobe_cache: Arc<RwLock<Option<(bool, Instant)>>>,
    update_cache: Arc<RwLock<std::collections::HashMap<String, CachedUpdateCheck>>>,
    last_health_fingerprint: Arc<Mutex<Option<String>>>,
}

impl SystemService {
    pub fn new(
        db: DbPools,
        config: ConfigStore,
        settings: SettingsService,
        started_at: DateTime<Utc>,
        secret_key_source: SecretKeySource,
        data_dir: PathBuf,
    ) -> Self {
        let backup_dir = data_dir.join("backups");
        let log_dir = data_dir.join("logs");
        Self {
            db,
            config,
            settings,
            started_at,
            secret_key_source,
            data_dir,
            backup_dir,
            log_dir,
            http_factory: marquee_integrations::HttpClientFactory::new_default(),
            ffprobe_cache: Arc::new(RwLock::new(None)),
            update_cache: Arc::new(RwLock::new(std::collections::HashMap::new())),
            last_health_fingerprint: Arc::new(Mutex::new(None)),
        }
    }

    pub fn with_http_factory(mut self, http_factory: marquee_integrations::HttpClientFactory) -> Self {
        self.http_factory = http_factory;
        self
    }

    pub async fn is_ffprobe_available(&self) -> bool {
        {
            let guard = self.ffprobe_cache.read().await;
            if let Some((available, checked_at)) = *guard
                && checked_at.elapsed() < FFPROBE_CACHE_TTL
            {
                return available;
            }
        }
        let available = ffprobe_available().await;
        let mut guard = self.ffprobe_cache.write().await;
        *guard = Some((available, Instant::now()));
        available
    }

    pub fn with_dirs(mut self, backup_dir: PathBuf, log_dir: PathBuf) -> Self {
        self.backup_dir = backup_dir;
        self.log_dir = log_dir;
        self
    }

    pub fn backup_dir(&self) -> &Path {
        &self.backup_dir
    }

    pub fn log_dir(&self) -> &Path {
        &self.log_dir
    }

    fn backend_label(&self) -> &'static str {
        match self.db.read().conn().get_database_backend() {
            DatabaseBackend::Sqlite => "sqlite",
            DatabaseBackend::Postgres => "postgres",
            DatabaseBackend::MySql => "mysql",
            _ => "unknown",
        }
    }

    pub async fn status(&self) -> SystemStatusView {
        let now = Utc::now();
        let uptime_seconds = (now - self.started_at).num_seconds().max(0);
        let probe_ok = self.is_ffprobe_available().await;
        let key_source = match self.secret_key_source {
            SecretKeySource::EnvVar => "env",
            SecretKeySource::File => "file",
            SecretKeySource::Ephemeral => "ephemeral",
        };
        SystemStatusView {
            version: env!("CARGO_PKG_VERSION").to_string(),
            git_sha: option_env!("MARQUEE_BUILD_GIT_SHA").map(str::to_string),
            git_branch: option_env!("MARQUEE_BUILD_GIT_BRANCH").map(str::to_string),
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            database_backend: self.backend_label().to_string(),
            started_at: self.started_at,
            uptime_seconds,
            ffprobe_available: probe_ok,
            secret_key_source: key_source.to_string(),
            config_dir: self.data_dir.display().to_string(),
        }
    }

    /// Checks whether a newer commit/version is available on the configured (or overridden)
    /// GitHub branch of `Marqueemedia/marquee`. Results are cached per branch for 5 minutes
    /// unless `force_refresh` is true. Never performs DB writes.
    pub async fn check_for_updates(
        &self,
        branch_override: Option<&str>,
        force_refresh: bool,
    ) -> Result<UpdateCheckView, CoreError> {
        self.check_for_updates_against(
            marquee_integrations::DEFAULT_GITHUB_API_BASE,
            marquee_integrations::DEFAULT_GITHUB_RAW_BASE,
            branch_override,
            force_refresh,
        )
        .await
    }

    /// Checks for updates against custom GitHub API/raw base URLs (used by integration tests).
    pub async fn check_for_updates_against(
        &self,
        api_base: &str,
        raw_base: &str,
        branch_override: Option<&str>,
        force_refresh: bool,
    ) -> Result<UpdateCheckView, CoreError> {
        let branch = match branch_override.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => marquee_integrations::validate_update_branch(raw)
                .map_err(|msg| CoreError::validation(msg, Some("branch")))?,
            None => self.settings.get_general().await?.update_branch,
        };

        let cached_entry = {
            let guard = self.update_cache.read().await;
            guard.get(&branch).cloned()
        };

        if !force_refresh
            && let Some(ref cached) = cached_entry
            && cached.checked_at.elapsed() < UPDATE_CHECK_CACHE_TTL
        {
            return Ok(cached.view.clone());
        }

        let current_version = env!("CARGO_PKG_VERSION").to_string();
        let current_sha = option_env!("MARQUEE_BUILD_GIT_SHA").map(str::to_string);
        let now = Utc::now();
        let if_none_match = cached_entry.as_ref().and_then(|c| c.etag.as_deref());

        let (view, new_etag) = match marquee_integrations::check_github_branch_update(
            &self.http_factory,
            api_base,
            raw_base,
            marquee_integrations::DEFAULT_UPDATE_REPO_OWNER,
            marquee_integrations::DEFAULT_UPDATE_REPO_NAME,
            &branch,
            if_none_match,
        )
        .await
        {
            Ok(marquee_integrations::BranchUpdateFetchResult::NotModified { etag }) => {
                if let Some(mut cached) = cached_entry {
                    cached.view.checked_at = now;
                    (cached.view, etag.or(cached.etag))
                } else {
                    (
                        UpdateCheckView {
                            branch: branch.clone(),
                            current_version,
                            current_sha,
                            latest_version: None,
                            latest_sha: None,
                            latest_commit_message: None,
                            latest_commit_date: None,
                            commit_url: None,
                            latest_changelog: None,
                            update_available: false,
                            checked_at: now,
                            error: Some("GitHub returned 304 Not Modified without cached state".to_string()),
                        },
                        None,
                    )
                }
            }
            Ok(marquee_integrations::BranchUpdateFetchResult::Updated(info)) => {
                let info = *info;
                let update_available = match (&current_sha, info.latest_version.as_deref()) {
                    (Some(local_sha), _) => {
                        let a = local_sha.to_ascii_lowercase();
                        let b = info.latest_sha.to_ascii_lowercase();
                        !a.starts_with(&b) && !b.starts_with(&a)
                    }
                    (None, Some(remote_ver)) => remote_ver.trim() != current_version.trim(),
                    (None, None) => false,
                };
                (
                    UpdateCheckView {
                        branch: info.branch,
                        current_version,
                        current_sha,
                        latest_version: info.latest_version,
                        latest_sha: Some(info.latest_sha),
                        latest_commit_message: info.latest_commit_message,
                        latest_commit_date: info.latest_commit_date,
                        commit_url: info.commit_url,
                        latest_changelog: info.latest_changelog.map(Into::into),
                        update_available,
                        checked_at: now,
                        error: None,
                    },
                    info.etag,
                )
            }
            Err(err) => (
                UpdateCheckView {
                    branch: branch.clone(),
                    current_version,
                    current_sha,
                    latest_version: None,
                    latest_sha: None,
                    latest_commit_message: None,
                    latest_commit_date: None,
                    commit_url: None,
                    latest_changelog: None,
                    update_available: false,
                    checked_at: now,
                    error: Some(err),
                },
                None,
            ),
        };

        if view.error.is_none() {
            let mut guard = self.update_cache.write().await;
            if guard.len() >= MAX_UPDATE_CACHE_ENTRIES
                && !guard.contains_key(&branch)
                && let Some(oldest_key) = guard
                    .iter()
                    .min_by_key(|(_, entry)| entry.checked_at)
                    .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest_key);
            }
            guard.insert(
                branch,
                CachedUpdateCheck {
                    view: view.clone(),
                    etag: new_etag,
                    checked_at: Instant::now(),
                },
            );
        }

        Ok(view)
    }

    pub async fn health(&self) -> Result<Vec<HealthCheckItem>, CoreError> {
        let conn = self.db.read().conn();
        let mut checks = Vec::new();

        // 0. SQLite network filesystem check (NFS/SMB/FUSE WAL hazard warning)
        if let Some(warning) = self.db.sqlite_network_fs_warning() {
            checks.push(HealthCheckItem {
                source: "DatabaseCheck".to_string(),
                severity: HealthSeverity::Warning,
                message: warning.to_string(),
            });
        }

        // 1. Root folders accessibility
        let folders = root_folders::Entity::find().all(conn).await?;
        let root_folder_paths: Vec<String> = folders.iter().map(|rf| rf.path.clone()).collect();
        if root_folder_paths.is_empty() {
            checks.push(HealthCheckItem {
                source: "RootFolderCheck".to_string(),
                severity: HealthSeverity::Warning,
                message: "No root folders are configured yet.".to_string(),
            });
        } else {
            let folder_paths = root_folder_paths.clone();
            let missing_paths = tokio::task::spawn_blocking(move || {
                folder_paths
                    .into_iter()
                    .filter(|p| {
                        let path = Path::new(p);
                        !path.exists() || !path.is_dir()
                    })
                    .collect::<Vec<_>>()
            })
            .await
            .map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("health folder check panicked: {e}"))
            })?;
            for missing in missing_paths {
                checks.push(HealthCheckItem {
                    source: "RootFolderCheck".to_string(),
                    severity: HealthSeverity::Error,
                    message: format!("Root folder '{missing}' is missing or inaccessible."),
                });
            }
        }

        // 2. Download clients & indexers
        let clients = download_clients::Entity::find()
            .filter(download_clients::Column::Enabled.eq(true))
            .all(conn)
            .await?;
        if clients.is_empty() {
            checks.push(HealthCheckItem {
                source: "DownloadClientCheck".to_string(),
                severity: HealthSeverity::Warning,
                message: "No enabled download clients configured.".to_string(),
            });
        }
        for c in &clients {
            if let Some(ref err) = c.last_error {
                checks.push(HealthCheckItem {
                    source: "DownloadClientCheck".to_string(),
                    severity: HealthSeverity::Warning,
                    message: format!(
                        "Download client '{}' reported an error: {}",
                        c.name,
                        redact_secrets_in_text(err)
                    ),
                });
            }
        }

        let enabled_indexers = indexers::Entity::find()
            .filter(indexers::Column::Enabled.eq(true))
            .all(conn)
            .await?;
        if enabled_indexers.is_empty() {
            checks.push(HealthCheckItem {
                source: "IndexerCheck".to_string(),
                severity: HealthSeverity::Warning,
                message: "No enabled indexers configured.".to_string(),
            });
        }
        for idx in &enabled_indexers {
            if let Some(ref err) = idx.last_error {
                checks.push(HealthCheckItem {
                    source: "IndexerCheck".to_string(),
                    severity: HealthSeverity::Warning,
                    message: format!(
                        "Indexer '{}' reported an error: {}",
                        idx.name,
                        redact_secrets_in_text(err)
                    ),
                });
            }
        }

        // 3. Media servers
        let failed_servers = media_servers::Entity::find()
            .filter(media_servers::Column::Enabled.eq(true))
            .filter(media_servers::Column::LastStatus.eq("error"))
            .all(conn)
            .await?;
        for srv in failed_servers {
            let err_msg = srv
                .last_error
                .as_deref()
                .map(redact_secrets_in_text)
                .unwrap_or_else(|| "unknown error".to_string());
            checks.push(HealthCheckItem {
                source: "MediaServerCheck".to_string(),
                severity: HealthSeverity::Warning,
                message: format!("Media server '{}' last sync failed: {err_msg}", srv.name),
            });
        }

        // 4. Dead-lettered outbox events
        let dead_outbox = outbox_events::Entity::find()
            .filter(outbox_events::Column::State.eq(OutboxState::Dead.as_str()))
            .count(conn)
            .await?;
        if dead_outbox > 0 {
            checks.push(HealthCheckItem {
                source: "OutboxCheck".to_string(),
                severity: HealthSeverity::Warning,
                message: format!("{dead_outbox} outbox event(s) are in dead-letter state."),
            });
        }

        // 5. Metadata provider (TMDB via relay or personal API key)
        let meta = self.settings.get_metadata().await?;
        if meta.tmdb_mode == "disabled" {
            checks.push(HealthCheckItem {
                source: "MetadataCheck".to_string(),
                severity: HealthSeverity::Warning,
                message: "TMDB metadata is disabled; enable the Marquee Metadata Relay or configure a TMDB API key.".to_string(),
            });
        }

        // 6. ffprobe availability
        let probe_ok = self.is_ffprobe_available().await;
        if !probe_ok {
            checks.push(HealthCheckItem {
                source: "MediaInfoCheck".to_string(),
                severity: HealthSeverity::Warning,
                message: "ffprobe was not found in PATH; media inspection will be limited."
                    .to_string(),
            });
        }

        // 7. Non-destructive storage topology & hardlink-boundary diagnostics
        let media_cfg = load_media_management_config(&self.config).await?;
        let rpm_rows = remote_path_mappings::Entity::find()
            .order_by_asc(remote_path_mappings::Column::Id)
            .all(conn)
            .await?;
        let mapping_rules: Vec<RemotePathMappingRule> = rpm_rows
            .into_iter()
            .map(|r| RemotePathMappingRule {
                host: r.host,
                remote_path: r.remote_path,
                local_path: r.local_path,
            })
            .collect();
        let topology_checks = self
            .run_storage_topology_checks(
                &root_folder_paths,
                &clients,
                &mapping_rules,
                media_cfg.use_hardlinks,
            )
            .await?;
        checks.extend(topology_checks);

        Ok(checks)
    }

    async fn run_storage_topology_checks(
        &self,
        root_folder_paths: &[String],
        clients: &[download_clients::Model],
        mappings: &[RemotePathMappingRule],
        use_hardlinks: bool,
    ) -> Result<Vec<HealthCheckItem>, CoreError> {
        let client_inputs: Vec<TopologyClientInput> = clients
            .iter()
            .filter_map(|c| {
                let ctype = c.client_type.parse::<DownloadClientType>().ok()?;
                let cid_str = c.id.to_string();
                let seed_relocate_raw = c
                    .seed_relocate_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let mapped_relocate_path = seed_relocate_raw.as_deref().map(|raw| {
                    let base = relocate_base_dir(raw);
                    if is_blackhole(ctype) {
                        base
                    } else {
                        apply_remote_path_mappings(&c.base_url, &cid_str, &base, mappings)
                    }
                });
                let mapped_download_paths: Vec<String> = if is_blackhole(ctype) {
                    vec![
                        mapped_relocate_path
                            .clone()
                            .unwrap_or_else(|| c.base_url.trim().to_string()),
                    ]
                } else {
                    mappings
                        .iter()
                        .filter(|m| {
                            remote_path_mapping_matches_client(&m.host, &c.base_url, &cid_str)
                        })
                        .map(|m| m.local_path.trim().to_string())
                        .filter(|p| !p.is_empty())
                        .collect()
                };
                Some(TopologyClientInput {
                    name: c.name.clone(),
                    client_type: ctype,
                    seed_relocate_raw,
                    mapped_relocate_path,
                    mapped_download_paths,
                })
            })
            .collect();

        let mut paths_to_probe: BTreeSet<String> = BTreeSet::new();
        for rf in root_folder_paths {
            paths_to_probe.insert(rf.clone());
        }
        for c in &client_inputs {
            if let Some(ref p) = c.mapped_relocate_path {
                paths_to_probe.insert(p.clone());
            }
            for p in &c.mapped_download_paths {
                paths_to_probe.insert(p.clone());
            }
        }

        let probe_list: Vec<String> = paths_to_probe.into_iter().collect();
        let dev_map = tokio::task::spawn_blocking(move || probe_path_devices(&probe_list))
            .await
            .map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("storage topology probe panicked: {e}"))
            })?;

        Ok(evaluate_storage_topology(
            root_folder_paths,
            &client_inputs,
            &dev_map,
            use_hardlinks,
        ))
    }

    /// Evaluate system health and emit a deduplicated `health_issue` outbox notification when
    /// new warnings or errors appear compared to the last observed degraded fingerprint.
    /// (Kept separate from `health()` so HTTP `GET /api/v1/system/health` remains strictly read-only.)
    pub async fn check_health_and_notify(&self) -> Result<Vec<HealthCheckItem>, CoreError> {
        let checks = self.health().await?;
        let degraded: Vec<&HealthCheckItem> = checks
            .iter()
            .filter(|c| c.severity != HealthSeverity::Ok)
            .collect();

        if degraded.is_empty() {
            let mut guard = self
                .last_health_fingerprint
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *guard = None;
            return Ok(checks);
        }

        let mut parts: Vec<String> = degraded
            .iter()
            .map(|c| format!("{:?}:{}:{}", c.severity, c.source, c.message))
            .collect();
        parts.sort();
        let mut hasher = Sha256::new();
        for p in &parts {
            hasher.update(p.as_bytes());
            hasher.update(b"\n");
        }
        let fingerprint = hex::encode(hasher.finalize());

        let changed = {
            let mut guard = self
                .last_health_fingerprint
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if guard.as_deref() == Some(fingerprint.as_str()) {
                false
            } else {
                *guard = Some(fingerprint.clone());
                true
            }
        };

        if changed {
            let issue_count = degraded.len();
            let summary_lines: Vec<String> = degraded
                .iter()
                .take(5)
                .map(|c| format!("[{}] {}", c.source, c.message))
                .collect();
            let message = if issue_count > 5 {
                format!(
                    "{} (+{} more)",
                    summary_lines.join("; "),
                    issue_count - 5
                )
            } else {
                summary_lines.join("; ")
            };
            let dedup_key = format!("health_issue:{}", &fingerprint[..16]);
            let payload = json!({
                "event": "health_issue",
                "title": format!("Marquee Health Issue ({issue_count})"),
                "message": message,
                "issue_count": issue_count,
                "issues": degraded,
            });
            self.db
                .write_tx(|tx| {
                    let dedup_key = dedup_key.clone();
                    let payload = payload.clone();
                    Box::pin(async move {
                        OutboxDispatcher::enqueue_in_tx(
                            tx,
                            OutboxEventInput {
                                topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                                dedup_key: Some(dedup_key),
                                payload,
                            },
                        )
                        .await?;
                        Ok::<(), CoreError>(())
                    })
                })
                .await?;
        }

        Ok(checks)
    }

    pub async fn diskspace(&self) -> Result<Vec<DiskSpaceView>, CoreError> {
        let folders = root_folders::Entity::find()
            .all(self.db.read().conn())
            .await?;
        let mut paths: BTreeSet<PathBuf> = BTreeSet::new();
        for rf in folders {
            paths.insert(PathBuf::from(rf.path));
        }
        paths.insert(self.data_dir.clone());

        let path_list: Vec<PathBuf> = paths.into_iter().collect();
        let results = tokio::task::spawn_blocking(move || {
            let mut out = Vec::new();
            for p in path_list {
                if !p.exists() {
                    continue;
                }
                if let Some((total, free)) = probe_disk_usage(&p) {
                    let used = total.saturating_sub(free);
                    out.push(DiskSpaceView {
                        path: p.to_string_lossy().to_string(),
                        label: p
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("/")
                            .to_string(),
                        total_bytes: total,
                        free_bytes: free,
                        used_bytes: used,
                    });
                }
            }
            out
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("diskspace task join failed: {e}")))?;

        Ok(results)
    }

    pub async fn diagnostics(&self) -> Result<SystemDiagnosticsView, CoreError> {
        let conn = self.db.read().conn();
        let now = Utc::now().fixed_offset();
        Ok(SystemDiagnosticsView {
            database_backend: self.backend_label().to_string(),
            libraries: libraries::Entity::find().count(conn).await?,
            media_items: media_items::Entity::find().count(conn).await?,
            version_targets: version_targets::Entity::find().count(conn).await?,
            media_files: media_files::Entity::find().count(conn).await?,
            download_clients: download_clients::Entity::find().count(conn).await?,
            indexers: indexers::Entity::find().count(conn).await?,
            tracked_downloads: tracked_downloads::Entity::find().count(conn).await?,
            active_sessions: sessions::Entity::find()
                .filter(sessions::Column::ExpiresAt.gt(now))
                .count(conn)
                .await?,
            jobs_queued: jobs::Entity::find()
                .filter(jobs::Column::State.eq(JobState::Queued.as_str()))
                .count(conn)
                .await?,
            jobs_running: jobs::Entity::find()
                .filter(jobs::Column::State.eq(JobState::Running.as_str()))
                .count(conn)
                .await?,
            jobs_failed: jobs::Entity::find()
                .filter(jobs::Column::State.eq(JobState::Failed.as_str()))
                .count(conn)
                .await?,
            outbox_pending: outbox_events::Entity::find()
                .filter(outbox_events::Column::State.eq(OutboxState::Pending.as_str()))
                .count(conn)
                .await?,
            outbox_dead: outbox_events::Entity::find()
                .filter(outbox_events::Column::State.eq(OutboxState::Dead.as_str()))
                .count(conn)
                .await?,
        })
    }

    pub async fn browse_fs(
        &self,
        path: Option<&str>,
        include_files: bool,
    ) -> Result<FsBrowseResult, CoreError> {
        let target = match path {
            Some(raw) => {
                if raw.chars().any(char::is_control) {
                    return Err(CoreError::validation(
                        "Path must not contain control characters",
                        Some("path"),
                    ));
                }
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    if cfg!(windows) {
                        PathBuf::from("C:\\")
                    } else {
                        PathBuf::from("/")
                    }
                } else {
                    if trimmed.split(['/', '\\']).any(|seg| seg == "..") {
                        return Err(CoreError::validation(
                            "Path must not contain '..' segments",
                            Some("path"),
                        ));
                    }
                    let pb = PathBuf::from(trimmed);
                    if pb
                        .components()
                        .any(|c| matches!(c, std::path::Component::ParentDir))
                    {
                        return Err(CoreError::validation(
                            "Path must not contain '..' segments",
                            Some("path"),
                        ));
                    }
                    pb
                }
            }
            None => {
                if cfg!(windows) {
                    PathBuf::from("C:\\")
                } else {
                    PathBuf::from("/")
                }
            }
        };

        let data_dir = self.data_dir.clone();
        tokio::task::spawn_blocking(move || {
            let canonical = std::fs::canonicalize(&target).map_err(|e| {
                CoreError::validation(
                    format!("Cannot access path '{}': {e}", target.display()),
                    Some("path"),
                )
            })?;
            if !canonical.is_dir() {
                return Err(CoreError::validation(
                    format!("Path '{}' is not a directory", canonical.display()),
                    Some("path"),
                ));
            }
            let canonical_data_dir = std::fs::canonicalize(&data_dir).ok();
            let in_data_dir = canonical_data_dir
                .as_deref()
                .is_some_and(|dd| canonical.starts_with(dd))
                || canonical.starts_with(&data_dir);

            let parent = canonical
                .parent()
                .map(|p| p.to_string_lossy().to_string());
            let mut entries = Vec::new();
            let rd = std::fs::read_dir(&canonical).map_err(|e| {
                CoreError::validation(
                    format!("Cannot read directory '{}': {e}", canonical.display()),
                    Some("path"),
                )
            })?;
            for item in rd.flatten() {
                let p = item.path();
                let Ok(meta) = std::fs::symlink_metadata(&p) else {
                    continue;
                };
                if meta.file_type().is_symlink() {
                    continue;
                }
                let is_dir = meta.is_dir();
                if !is_dir && !include_files {
                    continue;
                }
                let name = item.file_name().to_string_lossy().to_string();
                if !is_dir && in_data_dir && is_hidden_data_dir_file(&name) {
                    continue;
                }
                let modified_at = meta.modified().ok().map(DateTime::<Utc>::from);
                entries.push(FsEntryView {
                    name,
                    path: p.to_string_lossy().to_string(),
                    is_dir,
                    size_bytes: (!is_dir).then_some(meta.len()),
                    modified_at,
                });
            }
            entries.sort_by(|a, b| {
                b.is_dir
                    .cmp(&a.is_dir)
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            });
            entries.truncate(MAX_FS_BROWSE_ENTRIES);
            Ok(FsBrowseResult {
                path: canonical.to_string_lossy().to_string(),
                parent,
                entries,
            })
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("browse_fs task join failed: {e}")))?
    }
}

struct TopologyClientInput {
    name: String,
    client_type: DownloadClientType,
    seed_relocate_raw: Option<String>,
    mapped_relocate_path: Option<String>,
    mapped_download_paths: Vec<String>,
}

fn probe_path_devices(paths: &[String]) -> BTreeMap<String, u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mut out = BTreeMap::new();
        for p in paths {
            let trimmed = p.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(meta) = std::fs::metadata(trimmed) {
                out.insert(p.clone(), meta.dev());
            }
        }
        out
    }
    #[cfg(not(unix))]
    {
        let _ = paths;
        BTreeMap::new()
    }
}

fn is_unraid_user_share(path: &str) -> bool {
    let norm = path.trim().replace('\\', "/");
    norm == "/mnt/user"
        || norm.starts_with("/mnt/user/")
        || norm == "/mnt/user0"
        || norm.starts_with("/mnt/user0/")
}

fn is_unraid_disk_or_cache_share(path: &str) -> bool {
    let norm = path.trim().replace('\\', "/");
    if norm == "/mnt/cache" || norm.starts_with("/mnt/cache/") {
        return true;
    }
    if let Some(rest) = norm.strip_prefix("/mnt/disk") {
        let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits_len > 0 {
            let tail = &rest[digits_len..];
            return tail.is_empty() || tail.starts_with('/');
        }
    }
    false
}

fn evaluate_storage_topology(
    root_folder_paths: &[String],
    clients: &[TopologyClientInput],
    dev_map: &BTreeMap<String, u64>,
    use_hardlinks: bool,
) -> Vec<HealthCheckItem> {
    let mut checks = Vec::new();

    // 1. Flag legacy unsupported seed_relocate_path configurations on enabled clients.
    for c in clients {
        if c.seed_relocate_raw.is_some()
            && !is_blackhole(c.client_type)
            && !supports_relocate(c.client_type)
        {
            checks.push(HealthCheckItem {
                source: "StorageTopologyCheck".to_string(),
                severity: HealthSeverity::Warning,
                message: format!(
                    "Download client '{}' ({}) has seed_relocate_path configured, which is not supported by this client; clear it and use the client's native completed downloads folder instead.",
                    c.name, c.client_type
                ),
            });
        }
    }

    // 2. Detect Unraid user-share (/mnt/user) vs direct disk/cache-share (/mnt/cache, /mnt/diskN) mixing.
    let mut all_paths: Vec<&str> = root_folder_paths.iter().map(String::as_str).collect();
    for c in clients {
        if let Some(ref p) = c.mapped_relocate_path {
            all_paths.push(p.as_str());
        }
        for p in &c.mapped_download_paths {
            all_paths.push(p.as_str());
        }
    }
    let has_user_share = all_paths.iter().any(|p| is_unraid_user_share(p));
    let has_disk_or_cache = all_paths.iter().any(|p| is_unraid_disk_or_cache_share(p));
    if has_user_share && has_disk_or_cache {
        checks.push(HealthCheckItem {
            source: "StorageTopologyCheck".to_string(),
            severity: HealthSeverity::Warning,
            message: "Configured paths mix Unraid user shares (/mnt/user) with direct disk or cache pool paths (/mnt/cache or /mnt/disk*). Mixing these breaks hardlinks and risks data corruption — use a single unified share path (e.g. /mnt/user/data) or keep separate pools isolated.".to_string(),
        });
    }

    // 3. Cross-filesystem (st_dev) boundary diagnostics when hardlinks are enabled.
    if !use_hardlinks {
        return checks;
    }
    let root_devs: BTreeSet<u64> = root_folder_paths
        .iter()
        .filter_map(|p| dev_map.get(p).copied())
        .collect();
    if root_devs.is_empty() {
        return checks;
    }

    let mut warned_paths: BTreeSet<(String, String)> = BTreeSet::new();
    for c in clients {
        let is_torrent = client_protocol(c.client_type) == DownloadProtocol::Torrent;
        if !is_torrent && !is_blackhole(c.client_type) {
            continue;
        }
        if supports_relocate(c.client_type)
            && let Some(ref mapped_reloc) = c.mapped_relocate_path
            && let Some(reloc_dev) = dev_map.get(mapped_reloc)
        {
            if !root_devs.contains(reloc_dev)
                && warned_paths.insert((c.name.clone(), mapped_reloc.clone()))
            {
                checks.push(HealthCheckItem {
                    source: "StorageTopologyCheck".to_string(),
                    severity: HealthSeverity::Warning,
                    message: format!(
                        "Download client '{}' seed_relocate_path '{}' is on a different filesystem/mount than your library root folders. Hardlinks cannot cross mounts, Docker volumes, ZFS datasets, or Btrfs subvolumes — point seed_relocate_path onto the same shared mount/dataset as your library (or verify CoW reflinks / ZFS block cloning).",
                        c.name, mapped_reloc
                    ),
                });
            }
            // Either relocation lands on a library filesystem (valid cache->array setup)
            // or we already warned specifically about seed_relocate_path.
            continue;
        }

        for dl_path in &c.mapped_download_paths {
            let Some(dl_dev) = dev_map.get(dl_path) else {
                continue;
            };
            if !root_devs.contains(dl_dev) && warned_paths.insert((c.name.clone(), dl_path.clone()))
            {
                checks.push(HealthCheckItem {
                    source: "StorageTopologyCheck".to_string(),
                    severity: HealthSeverity::Warning,
                    message: format!(
                        "Download path '{}' for '{}' is on a different filesystem/mount than your library root folders. Hardlinks will fail and fall back to CoW reflink (Btrfs/XFS/OpenZFS 2.2+) or full copy (2x disk space). Mount a single shared parent volume (e.g. /data), keep downloads and media on the same ZFS dataset/Unraid share, or configure client-native incomplete→complete folders.",
                        dl_path, c.name
                    ),
                });
            }
        }
    }

    checks
}

fn is_hidden_data_dir_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with(".secret.key")
        || matches!(
            lower.as_str(),
            "secret.key"
                | "marquee.sqlite"
                | "marquee.sqlite-wal"
                | "marquee.sqlite-shm"
                | "marquee.sqlite-journal"
                | "marquee.db"
                | "marquee.db-wal"
                | "marquee.db-shm"
                | "marquee.db-journal"
        )
}

pub(super) fn validate_safe_filename(filename: &str) -> Result<String, CoreError> {
    if filename.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Invalid filename",
            Some("filename"),
        ));
    }
    let trimmed = filename.trim();
    if trimmed.is_empty()
        || trimmed != filename
        || trimmed.len() > 200
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.starts_with('.')
    {
        return Err(CoreError::validation(
            "Invalid filename",
            Some("filename"),
        ));
    }
    Ok(trimmed.to_string())
}

/// Opens a capability-confined directory handle (`cap-std::fs::Dir`), refusing symlinked roots.
///
/// Operations through the returned [`cap_std::fs::Dir`] use Linux `openat2(RESOLVE_BENEATH)` or
/// component-wise `openat(..., O_NOFOLLOW)`, eliminating multi-component symlink/traversal races.
pub(super) fn open_confined_dir(
    dir: &Path,
    label: &str,
) -> Result<cap_std::fs::Dir, CoreError> {
    if let Ok(meta) = std::fs::symlink_metadata(dir)
        && meta.file_type().is_symlink()
    {
        return Err(CoreError::validation(
            format!("{label} directory must not be a symbolic link"),
            Some("path"),
        ));
    }
    cap_std::fs::Dir::open_ambient_dir(dir, cap_std::ambient_authority()).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CoreError::NotFound(format!("{label} directory not found"))
        } else {
            CoreError::Internal(anyhow::anyhow!(
                "Failed opening {label} directory '{}': {e}",
                dir.display()
            ))
        }
    })
}

/// Opens a regular non-symlink file inside `dir` using a capability-confined [`cap_std::fs::Dir`]
/// handle so neither the leaf nor any intermediate directory component can escape `dir`.
pub(super) fn open_confined_regular_file(
    dir: &Path,
    safe_filename: &str,
    label: &str,
) -> Result<std::fs::File, CoreError> {
    let cap_dir = open_confined_dir(dir, label)?;
    let sym_meta = match cap_dir.symlink_metadata(safe_filename) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(CoreError::NotFound(format!(
                "{label} '{safe_filename}' not found"
            )));
        }
        Err(e) => {
            return Err(CoreError::Internal(anyhow::anyhow!(
                "Failed inspecting {label} '{safe_filename}': {e}"
            )));
        }
    };
    if sym_meta.file_type().is_symlink() || !sym_meta.file_type().is_file() {
        return Err(CoreError::validation(
            format!("{label} '{safe_filename}' must be a regular non-symlink file"),
            Some("filename"),
        ));
    }
    let cap_file = cap_dir.open(safe_filename).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CoreError::NotFound(format!("{label} '{safe_filename}' not found"))
        } else {
            CoreError::validation(
                format!("{label} '{safe_filename}' cannot be opened safely: {e}"),
                Some("filename"),
            )
        }
    })?;
    let std_file = cap_file.into_std();
    let fd_meta = std_file.metadata().map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "Failed stating {label} '{safe_filename}': {e}"
        ))
    })?;
    if !fd_meta.file_type().is_file() {
        return Err(CoreError::validation(
            format!("{label} '{safe_filename}' must be a regular non-symlink file"),
            Some("filename"),
        ));
    }
    Ok(std_file)
}

/// Removes a regular non-symlink file inside `dir` via a capability-confined [`cap_std::fs::Dir`]
/// handle (`unlinkat` relative to the open directory FD).
pub(super) fn remove_confined_regular_file(
    dir: &Path,
    safe_filename: &str,
    label: &str,
) -> Result<(), CoreError> {
    let cap_dir = open_confined_dir(dir, label)?;
    let sym_meta = match cap_dir.symlink_metadata(safe_filename) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(CoreError::NotFound(format!(
                "{label} '{safe_filename}' not found"
            )));
        }
        Err(e) => {
            return Err(CoreError::Internal(anyhow::anyhow!(
                "Failed inspecting {label} '{safe_filename}': {e}"
            )));
        }
    };
    if sym_meta.file_type().is_symlink() || !sym_meta.file_type().is_file() {
        return Err(CoreError::validation(
            format!("{label} '{safe_filename}' must be a regular non-symlink file"),
            Some("filename"),
        ));
    }
    cap_dir.remove_file(safe_filename).map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "Failed deleting {label} '{safe_filename}': {e}"
        ))
    })
}

/// Strictly bounded regular-file read from a capability-confined directory that avoids TOCTOU
/// path-escape races and memory exhaustion if a file grows after stat.
pub(super) fn read_confined_file_bounded(
    dir: &Path,
    safe_filename: &str,
    max_bytes: u64,
    label: &str,
) -> Result<Vec<u8>, CoreError> {
    use std::io::Read;

    let file = open_confined_regular_file(dir, safe_filename, label)?;
    let meta = file.metadata().map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "Failed stating {label} '{safe_filename}': {e}"
        ))
    })?;
    if meta.len() > max_bytes {
        return Err(CoreError::validation(
            format!("{label} exceeds maximum allowed size ({max_bytes} bytes)"),
            Some("filename"),
        ));
    }
    let mut buf = Vec::with_capacity(meta.len().min(max_bytes) as usize);
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed reading {label} '{safe_filename}': {e}"
            ))
        })?;
    if buf.len() as u64 > max_bytes {
        return Err(CoreError::validation(
            format!("{label} exceeds maximum allowed size ({max_bytes} bytes)"),
            Some("filename"),
        ));
    }
    Ok(buf)
}

fn probe_disk_usage(path: &Path) -> Option<(u64, u64)> {
    crate::media_fs::probe_disk_usage(path).map(|u| (u.total_bytes, u.available_bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use marquee_integrations::http::HttpClientFactory;
    use tempfile::TempDir;

    #[tokio::test]
    async fn check_health_and_notify_emits_deduplicated_health_issue_notification() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("health_notify.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let key = Arc::new(crate::crypto::SecretKey::ephemeral_for_tests());
        let cfg = ConfigStore::new(pools.clone(), key);
        let settings = SettingsService::new(cfg.clone(), HttpClientFactory::new_default());
        let sys = SystemService::new(
            pools.clone(),
            cfg,
            settings,
            Utc::now(),
            SecretKeySource::Ephemeral,
            dir.path().to_path_buf(),
        );

        // Fresh DB has warnings (no root folders, no download clients, etc.) -> emits 1 event.
        let checks = sys.check_health_and_notify().await.unwrap();
        assert!(!checks.is_empty());
        let count_after_first = outbox_events::Entity::find()
            .filter(outbox_events::Column::Topic.eq(OUTBOX_TOPIC_NOTIFICATION_DISPATCH))
            .count(pools.read().conn())
            .await
            .unwrap();
        assert_eq!(count_after_first, 1);

        // Second check with identical degraded state must NOT emit a duplicate notification.
        let _ = sys.check_health_and_notify().await.unwrap();
        let count_after_second = outbox_events::Entity::find()
            .filter(outbox_events::Column::Topic.eq(OUTBOX_TOPIC_NOTIFICATION_DISPATCH))
            .count(pools.read().conn())
            .await
            .unwrap();
        assert_eq!(count_after_second, 1);
    }

    #[tokio::test]
    async fn browse_fs_rejects_traversal_control_chars_skips_symlinks_and_hides_internal_files() {
        let dir = TempDir::new().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let outside_dir = dir.path().join("outside");
        std::fs::create_dir_all(&outside_dir).unwrap();

        // Populate internal sensitive files + a normal file + a normal subdir
        for name in [
            "secret.key",
            "marquee.db",
            "marquee.db-wal",
            "marquee.db-shm",
            "visible.txt",
        ] {
            std::fs::write(data_dir.join(name), b"test").unwrap();
        }
        std::fs::create_dir_all(data_dir.join("media")).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside_dir, data_dir.join("escape_link")).unwrap();
            std::os::unix::fs::symlink(data_dir.join("visible.txt"), data_dir.join("file_link"))
                .unwrap();
        }

        let db_path = dir.path().join("browse_fs.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let key = Arc::new(crate::crypto::SecretKey::ephemeral_for_tests());
        let cfg = ConfigStore::new(pools.clone(), key);
        let settings = SettingsService::new(cfg.clone(), HttpClientFactory::new_default());
        let sys = SystemService::new(
            pools,
            cfg,
            settings,
            Utc::now(),
            SecretKeySource::Ephemeral,
            data_dir.clone(),
        );

        // Rejects control characters and `..` segments
        assert!(sys.browse_fs(Some("/tmp\0bad"), false).await.is_err());
        assert!(sys.browse_fs(Some("/tmp\nbad"), false).await.is_err());
        let traversal = format!("{}/../outside", data_dir.display());
        assert!(sys.browse_fs(Some(&traversal), false).await.is_err());
        assert!(sys.browse_fs(Some("..\\outside"), false).await.is_err());

        // Browsing data_dir with include_files=true hides internal DB/secret files and skips symlinks
        let res = sys
            .browse_fs(Some(&data_dir.to_string_lossy()), true)
            .await
            .unwrap();
        let names: Vec<&str> = res.entries.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"media"), "normal subdir should be listed: {names:?}");
        assert!(names.contains(&"visible.txt"), "normal file should be listed: {names:?}");
        for hidden in ["secret.key", "marquee.db", "marquee.db-wal", "marquee.db-shm"] {
            assert!(!names.contains(&hidden), "internal file {hidden} must not be exposed");
        }
        #[cfg(unix)]
        {
            assert!(!names.contains(&"escape_link"), "directory symlink must be skipped");
            assert!(!names.contains(&"file_link"), "file symlink must be skipped");
        }
    }

    #[test]
    fn storage_topology_flags_unsupported_relocate_unraid_mix_and_cross_device_mounts() {
        let roots = vec!["/mnt/user/data/media".to_string()];
        let clients = vec![
            TopologyClientInput {
                name: "Legacy rTorrent".to_string(),
                client_type: DownloadClientType::Rtorrent,
                seed_relocate_raw: Some("/data/seeding".to_string()),
                mapped_relocate_path: Some("/data/seeding".to_string()),
                mapped_download_paths: vec![],
            },
            TopologyClientInput {
                name: "qBit Split".to_string(),
                client_type: DownloadClientType::Qbittorrent,
                seed_relocate_raw: None,
                mapped_relocate_path: None,
                mapped_download_paths: vec!["/mnt/cache/downloads".to_string()],
            },
        ];
        let mut devs = BTreeMap::new();
        devs.insert("/mnt/user/data/media".to_string(), 100);
        devs.insert("/mnt/cache/downloads".to_string(), 200);

        let checks = evaluate_storage_topology(&roots, &clients, &devs, true);
        assert!(
            checks
                .iter()
                .any(|c| c.source == "StorageTopologyCheck"
                    && c.message.contains("Legacy rTorrent")
                    && c.message.contains("not supported")),
            "expected unsupported relocate warning, got {checks:?}"
        );
        assert!(
            checks
                .iter()
                .any(|c| c.source == "StorageTopologyCheck" && c.message.contains("Unraid")),
            "expected Unraid user-share vs cache-share warning, got {checks:?}"
        );
        assert!(
            checks
                .iter()
                .any(|c| c.source == "StorageTopologyCheck"
                    && c.message.contains("/mnt/cache/downloads")
                    && c.message.contains("different filesystem")),
            "expected cross-device hardlink warning, got {checks:?}"
        );
    }

    #[test]
    fn storage_topology_accepts_same_device_relocate_and_warns_when_relocate_still_cross_device() {
        let roots = vec!["/data/media/movies".to_string()];

        // Cache RPM is on dev 200, but seed_relocate_path is on dev 100 (same as library) -> no warning!
        let good_client = vec![TopologyClientInput {
            name: "qBit Tiered".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            seed_relocate_raw: Some("/data/torrents/seeding/{category}".to_string()),
            mapped_relocate_path: Some("/data/torrents/seeding".to_string()),
            mapped_download_paths: vec!["/nvme/downloads".to_string()],
        }];
        let mut good_devs = BTreeMap::new();
        good_devs.insert("/data/media/movies".to_string(), 100);
        good_devs.insert("/data/torrents/seeding".to_string(), 100);
        good_devs.insert("/nvme/downloads".to_string(), 200);

        let good_checks = evaluate_storage_topology(&roots, &good_client, &good_devs, true);
        assert!(
            good_checks.is_empty(),
            "same-device relocate target should suppress cache mismatch warning: {good_checks:?}"
        );

        // Relocate target is STILL on dev 300 (different from library dev 100) -> explicit warning!
        let mut bad_devs = good_devs;
        bad_devs.insert("/data/torrents/seeding".to_string(), 300);
        let bad_checks = evaluate_storage_topology(&roots, &good_client, &bad_devs, true);
        assert_eq!(bad_checks.len(), 1);
        assert!(bad_checks[0].message.contains("seed_relocate_path"));
        assert!(bad_checks[0].message.contains("different filesystem"));

        // When hardlinks are disabled, cross-device hardlink warnings are suppressed.
        let disabled_checks = evaluate_storage_topology(&roots, &good_client, &bad_devs, false);
        assert!(disabled_checks.is_empty());
    }
}
