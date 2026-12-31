//! System status, health diagnostics, storage topology checks, and disk space.
//!
//! Owns `SystemService` and read-only system probes (`status`, `diskspace`, `diagnostics`),
//! delegating health evaluation to `system::health`, topology checks to `system::topology`,
//! backups/key-rotation to `system::backups`, logs to `system::logs`, updates to
//! `system::updates`, and host browsing to `system::fs_browse`.
//! Invariants: DB checks use `ReadDb`; blocking probes run via `spawn_blocking` with bounded
//! instance-owned caches and zero mutable process-global state.

mod backups;
mod changelog;
mod fs_browse;
mod health;
mod logs;
mod topology;
mod updates;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use sea_orm::{
    ColumnTrait, DatabaseBackend, EntityTrait, PaginatorTrait, QueryFilter, QuerySelect,
    sea_query::Expr,
};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use marquee_db::{
    DbPools,
    entities::{
        download_clients, indexers, jobs, libraries, media_files, media_items, root_folders,
        sessions, tracked_downloads, version_targets,
    },
};
use marquee_domain::{JobState, OutboxState};
use marquee_integrations::mediainfo::ffprobe_available;

use crate::auth::SessionStore;
use crate::config_store::ConfigStore;
use crate::crypto::SecretKeySource;
use crate::error::CoreError;
use crate::events::EventBus;
use crate::settings::SettingsService;

pub use self::backups::{
    AppliedDbRestoreSummary, BackupEntryView, BackupKind, BackupPolicy, BackupRestoreSummary,
    ConfigBackupJobHandler, DEFAULT_BACKUP_RETENTION_PER_KIND, JOB_CONFIG_BACKUP,
    KeyRotationSummary, PENDING_DB_RESTORE_FILENAME, PENDING_DB_RESTORE_META_FILENAME,
    SettingDescriptor, StagedDbRestoreView, apply_staged_database_restore_if_pending,
    restore_sqlite_database_offline, rotate_database_secret_key, find_setting_descriptor,
    setting_descriptors, validate_sqlite_snapshot_file,
};
pub use self::changelog::{ChangelogEntry, embedded_changelog};
pub use self::fs_browse::{FsBrowseResult, FsEntryKind, FsEntryView};
pub(in crate::system) use self::fs_browse::{
    open_confined_dir, open_confined_regular_file, read_confined_file_bounded,
    remove_confined_regular_file, validate_safe_filename,
};
pub use self::logs::{LogFileView, LogTailView};
pub use self::updates::UpdateCheckView;
use self::updates::CachedUpdateCheck;

const FFPROBE_CACHE_TTL: Duration = Duration::from_secs(60);

/// Returns a trimmed, non-empty compile-time build env var (filtering out `""`).
pub(super) fn non_empty_build_env(raw: Option<&'static str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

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

#[derive(Clone)]
pub struct SystemService {
    pub(super) db: DbPools,
    pub(super) config: ConfigStore,
    pub(super) settings: SettingsService,
    started_at: DateTime<Utc>,
    secret_key_source: SecretKeySource,
    pub(super) data_dir: PathBuf,
    pub(super) backup_dir: PathBuf,
    pub(super) log_dir: PathBuf,
    pub(super) http_factory: marquee_integrations::HttpClientFactory,
    ffprobe_cache: Arc<RwLock<Option<(bool, Instant)>>>,
    ffprobe_flight: Arc<tokio::sync::Mutex<()>>,
    pub(in crate::system) update_cache: Arc<RwLock<std::collections::HashMap<String, CachedUpdateCheck>>>,
    pub(super) update_flight: Arc<tokio::sync::Mutex<()>>,
    pub(super) staged_restore_lock: Arc<tokio::sync::Mutex<()>>,
    pub(super) last_health_fingerprint: Arc<Mutex<Option<String>>>,
    pub(super) events: Option<EventBus>,
    pub(super) sessions: Option<SessionStore>,
    pub(super) orphan_report_cache: Option<crate::acquisition::OrphanReportCache>,
    pub(super) subtitle_health_lookup: Option<Arc<dyn crate::hooks::SubtitleHealthLookup>>,
    pub(super) iam_lifecycle_hooks: Vec<Arc<dyn crate::hooks::IamLifecycleHook>>,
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
            ffprobe_flight: Arc::new(tokio::sync::Mutex::new(())),
            update_cache: Arc::new(RwLock::new(std::collections::HashMap::new())),
            update_flight: Arc::new(tokio::sync::Mutex::new(())),
            staged_restore_lock: Arc::new(tokio::sync::Mutex::new(())),
            last_health_fingerprint: Arc::new(Mutex::new(None)),
            events: None,
            sessions: None,
            orphan_report_cache: None,
            subtitle_health_lookup: None,
            iam_lifecycle_hooks: Vec::new(),
        }
    }

    pub fn with_iam_lifecycle_hook(
        mut self,
        hook: Arc<dyn crate::hooks::IamLifecycleHook>,
    ) -> Self {
        self.iam_lifecycle_hooks.push(hook);
        self
    }

    pub fn with_events(mut self, events: EventBus) -> Self {
        self.events = Some(events);
        self
    }

    pub fn with_sessions(mut self, sessions: SessionStore) -> Self {
        self.sessions = Some(sessions);
        self
    }

    pub fn with_orphan_report_cache(
        mut self,
        cache: crate::acquisition::OrphanReportCache,
    ) -> Self {
        self.orphan_report_cache = Some(cache);
        self
    }

    pub fn with_subtitle_health_lookup(
        mut self,
        lookup: Arc<dyn crate::hooks::SubtitleHealthLookup>,
    ) -> Self {
        self.subtitle_health_lookup = Some(lookup);
        self
    }

    pub fn with_http_factory(
        mut self,
        http_factory: marquee_integrations::HttpClientFactory,
    ) -> Self {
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
        // Singleflight cold probe so concurrent status/health requests do not spawn duplicate processes.
        let _flight = self.ffprobe_flight.lock().await;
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
            git_sha: non_empty_build_env(option_env!("MARQUEE_BUILD_GIT_SHA")),
            git_branch: non_empty_build_env(option_env!("MARQUEE_BUILD_GIT_BRANCH")),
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

        let job_counts_fut = async {
            let rows: Vec<(String, i64)> = jobs::Entity::find()
                .select_only()
                .column(jobs::Column::State)
                .column_as(sea_orm::ExprTrait::count(Expr::col(jobs::Column::Id)), "cnt")
                .group_by(jobs::Column::State)
                .into_tuple()
                .all(conn)
                .await?;
            let mut map: BTreeMap<String, u64> = BTreeMap::new();
            for (state, cnt) in rows {
                map.insert(state, cnt.max(0) as u64);
            }
            Ok::<BTreeMap<String, u64>, sea_orm::DbErr>(map)
        };
        let outbox_counts_fut = async {
            let rows: Vec<(String, i64)> = marquee_db::entities::outbox_events::Entity::find()
                .select_only()
                .column(marquee_db::entities::outbox_events::Column::State)
                .column_as(
                    sea_orm::ExprTrait::count(Expr::col(
                        marquee_db::entities::outbox_events::Column::Id,
                    )),
                    "cnt",
                )
                .group_by(marquee_db::entities::outbox_events::Column::State)
                .into_tuple()
                .all(conn)
                .await?;
            let mut map: BTreeMap<String, u64> = BTreeMap::new();
            for (state, cnt) in rows {
                map.insert(state, cnt.max(0) as u64);
            }
            Ok::<BTreeMap<String, u64>, sea_orm::DbErr>(map)
        };

        let (
            libraries_cnt,
            media_items_cnt,
            version_targets_cnt,
            media_files_cnt,
            download_clients_cnt,
            indexers_cnt,
            tracked_downloads_cnt,
            active_sessions_cnt,
            job_counts,
            outbox_counts,
        ) = tokio::try_join!(
            libraries::Entity::find().count(conn),
            media_items::Entity::find().count(conn),
            version_targets::Entity::find().count(conn),
            media_files::Entity::find().count(conn),
            download_clients::Entity::find().count(conn),
            indexers::Entity::find().count(conn),
            tracked_downloads::Entity::find().count(conn),
            sessions::Entity::find()
                .filter(sessions::Column::ExpiresAt.gt(now))
                .count(conn),
            job_counts_fut,
            outbox_counts_fut,
        )?;

        Ok(SystemDiagnosticsView {
            database_backend: self.backend_label().to_string(),
            libraries: libraries_cnt,
            media_items: media_items_cnt,
            version_targets: version_targets_cnt,
            media_files: media_files_cnt,
            download_clients: download_clients_cnt,
            indexers: indexers_cnt,
            tracked_downloads: tracked_downloads_cnt,
            active_sessions: active_sessions_cnt,
            jobs_queued: job_counts.get(JobState::Queued.as_str()).copied().unwrap_or(0),
            jobs_running: job_counts
                .get(JobState::Running.as_str())
                .copied()
                .unwrap_or(0),
            jobs_failed: job_counts.get(JobState::Failed.as_str()).copied().unwrap_or(0),
            outbox_pending: outbox_counts
                .get(OutboxState::Pending.as_str())
                .copied()
                .unwrap_or(0),
            outbox_dead: outbox_counts
                .get(OutboxState::Dead.as_str())
                .copied()
                .unwrap_or(0),
        })
    }
}

fn probe_disk_usage(path: &Path) -> Option<(u64, u64)> {
    crate::media_fs::probe_disk_usage(path).map(|u| (u.total_bytes, u.available_bytes))
}
