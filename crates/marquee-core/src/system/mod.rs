mod backups;
mod logs;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use sea_orm::{ColumnTrait, DatabaseBackend, EntityTrait, PaginatorTrait, QueryFilter};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::sync::RwLock;

use marquee_db::{
    DbPools,
    entities::{
        download_clients, indexers, jobs, libraries, media_files, media_items, media_servers,
        outbox_events, root_folders, sessions, tracked_downloads, version_targets,
    },
};
use marquee_domain::{JobState, OutboxState};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::mediainfo::ffprobe_available;

use crate::config_store::ConfigStore;
use crate::crypto::SecretKeySource;
use crate::error::CoreError;
use crate::media_fs::OUTBOX_TOPIC_NOTIFICATION_DISPATCH;
use crate::outbox::{OutboxDispatcher, OutboxEventInput};
use crate::settings::SettingsService;

pub use self::backups::{
    BackupEntryView, BackupRestoreSummary, ConfigBackupJobHandler, JOB_CONFIG_BACKUP,
};
pub use self::logs::{LogFileView, LogTailView};

const MAX_FS_BROWSE_ENTRIES: usize = 2_000;
const FFPROBE_CACHE_TTL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemStatusView {
    pub version: String,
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
    ffprobe_cache: Arc<RwLock<Option<(bool, Instant)>>>,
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
            ffprobe_cache: Arc::new(RwLock::new(None)),
            last_health_fingerprint: Arc::new(Mutex::new(None)),
        }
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
        if folders.is_empty() {
            checks.push(HealthCheckItem {
                source: "RootFolderCheck".to_string(),
                severity: HealthSeverity::Warning,
                message: "No root folders are configured yet.".to_string(),
            });
        } else {
            let folder_paths: Vec<String> = folders.into_iter().map(|rf| rf.path).collect();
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

        // 5. Metadata API key
        let meta = self.settings.get_metadata().await?;
        if !meta.has_tmdb_api_key {
            checks.push(HealthCheckItem {
                source: "MetadataCheck".to_string(),
                severity: HealthSeverity::Warning,
                message: "TMDB API key is not configured.".to_string(),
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

        Ok(checks)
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

fn is_hidden_data_dir_file(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "secret.key" | "marquee.db" | "marquee.db-wal" | "marquee.db-shm" | "marquee.db-journal"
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

pub(super) fn resolve_confined_regular_file(
    dir: &Path,
    safe_filename: &str,
    label: &str,
) -> Result<PathBuf, CoreError> {
    let candidate = dir.join(safe_filename);
    let meta = match std::fs::symlink_metadata(&candidate) {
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
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(CoreError::validation(
            format!("{label} '{safe_filename}' must be a regular non-symlink file"),
            Some("filename"),
        ));
    }
    let canon_dir = std::fs::canonicalize(dir).map_err(|e| {
        CoreError::Internal(anyhow::anyhow!("Failed canonicalizing directory: {e}"))
    })?;
    let canon_file = std::fs::canonicalize(&candidate).map_err(|e| {
        CoreError::Internal(anyhow::anyhow!("Failed canonicalizing {label}: {e}"))
    })?;
    if !canon_file.starts_with(&canon_dir) {
        return Err(CoreError::validation(
            format!("{label} '{safe_filename}' escapes its confined directory"),
            Some("filename"),
        ));
    }
    Ok(canon_file)
}

/// Strictly bounded regular-file read that avoids TOCTOU memory exhaustion if a file grows
/// after `symlink_metadata`.
pub(super) fn read_confined_file_bounded(
    path: &Path,
    max_bytes: u64,
    label: &str,
    safe_filename: &str,
) -> Result<Vec<u8>, CoreError> {
    use std::io::Read;

    let file = std::fs::File::open(path).map_err(|e| {
        CoreError::Internal(anyhow::anyhow!(
            "Failed opening {label} '{safe_filename}': {e}"
        ))
    })?;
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
        let pools = DbPools::connect_and_migrate(&url).await.unwrap();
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
        let pools = DbPools::connect_and_migrate(&url).await.unwrap();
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
}
