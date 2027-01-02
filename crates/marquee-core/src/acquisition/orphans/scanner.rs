//! Fail-closed orphan `/downloads` disk scanner, root disjointness validation, and live client snapshot.
//!
//! Owns `AcquisitionService::{discover_orphan_root_candidates, validate_orphan_scan_roots,
//! scan_orphan_downloads, get_orphan_report_snapshot}` plus `snapshot_healthy_clients_and_active_paths`
//! shared with `orphans::reclaim`.
//! Does *not* perform file deletion (`orphans::reclaim`).
//! Invariants: aborts fail-closed if *any* enabled download client is unreachable; refuses roots
//! overlapping library `root_folders`, `recycle_bin_path`, `data_dir`, or forbidden system paths;
//! never follows symlinks; computes Unix `nlink == 1` true-reclaimable bytes inside `spawn_blocking`.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration as StdDuration, SystemTime};

use chrono::{DateTime, Utc};
use marquee_db::entities::{download_clients, remote_path_mappings, root_folders, tracked_downloads};
use marquee_domain::DownloadClientType;
use marquee_integrations::downloads::{
    RemotePathMappingRule, apply_remote_path_mappings, client_capabilities,
};
use marquee_integrations::http::redact_secrets_in_text;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
use tokio_util::sync::CancellationToken;
use walkdir::WalkDir;

use crate::acquisition::AcquisitionService;
use crate::acquisition::cdh::finalize::is_equal_or_ancestor_norm;
use crate::acquisition::cdh::{apply_mapped_path, normalize_match_title, relocate_base_dir};
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::media_fs::{
    is_forbidden_system_path_async, load_media_management_config,
};
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

use super::{
    OrphanEntryKind, OrphanEntryView, OrphanReportSnapshot, OrphanScanReport,
    OrphanScanRootCandidate,
};

const ORPHAN_CLIENT_POLL_TIMEOUT: StdDuration = StdDuration::from_secs(25);
const MAX_ORPHAN_ENTRIES_PER_REPORT: usize = 2_000;

pub(super) struct ActiveClientSnapshot {
    pub clients_checked: usize,
    /// Normalized absolute paths actively owned by live client queues (root output paths and
    /// concrete file paths from `list_files` when available).
    pub active_paths: Vec<PathBuf>,
    /// Normalized release titles of non-terminal `tracked_downloads` rows (defense-in-depth).
    pub active_tracked_titles: HashSet<String>,
}

pub(super) struct ProtectedPaths {
    pub root_folders: Vec<PathBuf>,
    pub recycle_bin: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
}

pub(super) fn normalize_path_key(p: &Path) -> String {
    let raw = p.to_string_lossy().replace('\\', "/");
    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty() && !raw.is_empty() {
        "/".to_string()
    } else if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_string()
    }
}

pub(super) fn paths_overlap(a: &Path, b: &Path) -> bool {
    is_equal_or_ancestor_norm(a, b) || is_equal_or_ancestor_norm(b, a)
}

#[cfg(unix)]
fn file_nlink(meta: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.nlink()
}

#[cfg(not(unix))]
fn file_nlink(_meta: &std::fs::Metadata) -> u64 {
    1
}

pub(super) fn check_protected_overlap(candidate: &Path, protected: &ProtectedPaths) -> Result<(), String> {
    for rf in &protected.root_folders {
        if paths_overlap(candidate, rf) {
            return Err(format!(
                "Path '{}' overlaps library root folder '{}'",
                candidate.display(),
                rf.display()
            ));
        }
    }
    if let Some(ref rb) = protected.recycle_bin
        && paths_overlap(candidate, rb)
    {
        return Err(format!(
            "Path '{}' overlaps recycle bin path '{}'",
            candidate.display(),
            rb.display()
        ));
    }
    if let Some(ref dd) = protected.data_dir
        && paths_overlap(candidate, dd)
    {
        return Err(format!(
            "Path '{}' overlaps Marquee data directory '{}'",
            candidate.display(),
            dd.display()
        ));
    }
    Ok(())
}

pub(super) fn canonicalize_protected_paths_sync(raw: &ProtectedPaths) -> ProtectedPaths {
    let mut rfs = Vec::with_capacity(raw.root_folders.len() * 2);
    for rf in &raw.root_folders {
        rfs.push(rf.clone());
        if let Ok(c) = std::fs::canonicalize(rf)
            && c != *rf
        {
            rfs.push(c);
        }
    }
    let recycle_bin = raw
        .recycle_bin
        .as_ref()
        .map(|rb| std::fs::canonicalize(rb).unwrap_or_else(|_| rb.clone()));
    let data_dir = raw
        .data_dir
        .as_ref()
        .map(|dd| std::fs::canonicalize(dd).unwrap_or_else(|_| dd.clone()));
    ProtectedPaths {
        root_folders: rfs,
        recycle_bin,
        data_dir,
    }
}

fn join_client_file_path(base: &Path, rel: &str) -> Option<PathBuf> {
    let cleaned = rel.trim().replace('\\', "/");
    let stripped = cleaned.trim_start_matches('/');
    if stripped.is_empty()
        || stripped.split('/').any(|seg| seg == "..")
        || stripped.chars().any(char::is_control)
    {
        return None;
    }
    let base_s = base.to_string_lossy().replace('\\', "/");
    let base_trim = base_s.trim_end_matches('/');
    if base_trim.is_empty() {
        Some(PathBuf::from(format!("/{stripped}")))
    } else {
        Some(PathBuf::from(format!("{base_trim}/{stripped}")))
    }
}

impl AcquisitionService {
    pub(super) async fn load_protected_paths(&self) -> Result<ProtectedPaths, CoreError> {
        let conn = self.db.read().conn();
        let root_folders: Vec<PathBuf> = root_folders::Entity::find()
            .all(conn)
            .await?
            .into_iter()
            .filter_map(|r| {
                let t = r.path.trim();
                (!t.is_empty()).then(|| PathBuf::from(t))
            })
            .collect();
        let media_cfg = load_media_management_config(&self.config_store).await?;
        let recycle_bin = media_cfg
            .recycle_bin_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        Ok(ProtectedPaths {
            root_folders,
            recycle_bin,
            data_dir: self.data_dir.clone(),
        })
    }

    /// Validates a single candidate orphan scan root against all disjointness & safety rules.
    /// Returns the canonicalized directory path on success.
    pub async fn validate_single_orphan_scan_root(&self, raw: &str) -> Result<PathBuf, CoreError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.len() > 4096 || trimmed.chars().any(char::is_control) {
            return Err(CoreError::validation(
                "Orphan scan root must be a non-empty path without control characters",
                Some("orphan_scan_roots"),
            ));
        }
        let path = PathBuf::from(trimmed);
        if !path.is_absolute()
            || path
                .components()
                .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(CoreError::validation(
                format!("Orphan scan root '{trimmed}' must be an absolute path without '..'"),
                Some("orphan_scan_roots"),
            ));
        }
        if is_forbidden_system_path_async(path.clone()).await? {
            return Err(CoreError::validation(
                format!("Orphan scan root '{trimmed}' points to a protected system directory"),
                Some("orphan_scan_roots"),
            ));
        }
        let protected = self.load_protected_paths().await?;
        check_protected_overlap(&path, &protected)
            .map_err(|msg| CoreError::validation(msg, Some("orphan_scan_roots")))?;

        let path_clone = path.clone();
        let canon = tokio::task::spawn_blocking(move || -> Result<PathBuf, CoreError> {
            let meta = std::fs::symlink_metadata(&path_clone).map_err(|e| {
                CoreError::validation(
                    format!("Orphan scan root '{}' is not accessible: {e}", path_clone.display()),
                    Some("orphan_scan_roots"),
                )
            })?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(CoreError::validation(
                    format!(
                        "Orphan scan root '{}' must be an existing non-symlink directory",
                        path_clone.display()
                    ),
                    Some("orphan_scan_roots"),
                ));
            }
            let canon = std::fs::canonicalize(&path_clone).map_err(|e| {
                CoreError::validation(
                    format!(
                        "Failed to canonicalize orphan scan root '{}': {e}",
                        path_clone.display()
                    ),
                    Some("orphan_scan_roots"),
                )
            })?;
            let canon_protected = canonicalize_protected_paths_sync(&protected);
            check_protected_overlap(&canon, &canon_protected)
                .map_err(|msg| CoreError::validation(msg, Some("orphan_scan_roots")))?;
            Ok(canon)
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("orphan root validation panicked: {e}")))??;

        if is_forbidden_system_path_async(canon.clone()).await? {
            return Err(CoreError::validation(
                format!(
                    "Orphan scan root '{}' resolves to a protected system directory",
                    canon.display()
                ),
                Some("orphan_scan_roots"),
            ));
        }
        Ok(canon)
    }

    pub async fn validate_orphan_scan_roots(
        &self,
        roots: &[String],
    ) -> Result<Vec<(String, PathBuf)>, CoreError> {
        const MAX_ORPHAN_SCAN_ROOTS: usize = 32;
        if roots.len() > MAX_ORPHAN_SCAN_ROOTS {
            return Err(CoreError::validation(
                format!("orphan_scan_roots cannot exceed {MAX_ORPHAN_SCAN_ROOTS} entries"),
                Some("orphan_scan_roots"),
            ));
        }
        let mut out = Vec::with_capacity(roots.len());
        let mut seen = HashSet::new();
        for raw in roots {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let canon = self.validate_single_orphan_scan_root(trimmed).await?;
            let key = normalize_path_key(&canon);
            if seen.insert(key) {
                out.push((trimmed.to_string(), canon));
            }
        }
        Ok(out)
    }

    /// Discovers candidate download roots from `remote_path_mappings.local_path` and
    /// `download_clients.seed_relocate_path`, annotating opt-in status and eligibility.
    pub async fn discover_orphan_root_candidates(
        &self,
        opted_in_roots: &[String],
    ) -> Result<Vec<OrphanScanRootCandidate>, CoreError> {
        let conn = self.db.read().conn();
        let mappings = remote_path_mappings::Entity::find().all(conn).await?;
        let clients = download_clients::Entity::find().all(conn).await?;
        let rpm_rules: Vec<RemotePathMappingRule> = mappings
            .iter()
            .map(|m| RemotePathMappingRule {
                host: m.host.clone(),
                remote_path: m.remote_path.clone(),
                local_path: m.local_path.clone(),
            })
            .collect();

        let opted_keys: HashSet<String> = opted_in_roots
            .iter()
            .map(|s| normalize_path_key(Path::new(s.trim())))
            .collect();

        let mut raw_candidates: Vec<(String, String)> = Vec::new();
        for m in &mappings {
            let p = m.local_path.trim().trim_end_matches(['/', '\\']);
            if !p.is_empty() {
                raw_candidates.push((
                    p.to_string(),
                    format!("Remote path mapping ({})", m.host),
                ));
            }
        }
        for c in &clients {
            if let Some(ref sr) = c.seed_relocate_path {
                let base = relocate_base_dir(sr);
                if !base.is_empty() {
                    let mapped = apply_remote_path_mappings(
                        &c.base_url,
                        &c.id.to_string(),
                        &base,
                        &rpm_rules,
                    );
                    let clean = mapped.trim().trim_end_matches(['/', '\\']);
                    if !clean.is_empty() {
                        raw_candidates.push((
                            clean.to_string(),
                            format!("Seed relocate path ({})", c.name),
                        ));
                    }
                }
            }
        }
        for r in opted_in_roots {
            let clean = r.trim().trim_end_matches(['/', '\\']);
            if !clean.is_empty() {
                raw_candidates.push((clean.to_string(), "Configured scan root".to_string()));
            }
        }

        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for (path, source) in raw_candidates {
            let key = normalize_path_key(Path::new(&path));
            if !seen.insert(key.clone()) {
                continue;
            }
            let opted_in = opted_keys.contains(&key);
            let (eligible, ineligible_reason) =
                match self.validate_single_orphan_scan_root(&path).await {
                    Ok(_) => (true, None),
                    Err(e) => (false, Some(e.to_string())),
                };
            out.push(OrphanScanRootCandidate {
                path,
                source,
                opted_in,
                eligible,
                ineligible_reason,
            });
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }

    /// Snapshots 100% of enabled download clients and non-terminal `tracked_downloads`.
    /// Aborts fail-closed if *any* enabled client fails to initialize, poll, or list files.
    pub(super) async fn snapshot_healthy_clients_and_active_paths(
        &self,
        scan_roots: &[PathBuf],
        cancel: &CancellationToken,
    ) -> Result<ActiveClientSnapshot, CoreError> {
        let (clients, active_tds) = {
            let conn = self.db.read().conn();
            let clients = download_clients::Entity::find()
                .filter(download_clients::Column::Enabled.eq(true))
                .order_by_asc(download_clients::Column::Priority)
                .all(conn)
                .await?;
            let active_tds = tracked_downloads::Entity::find()
                .filter(
                    tracked_downloads::Column::State
                        .is_not_in(["imported", "failed", "removed", "cancelled"]),
                )
                .all(conn)
                .await?;
            (clients, active_tds)
        };
        let mappings = self.load_remote_path_rules().await?;

        let mut active_paths: Vec<PathBuf> = Vec::new();
        for c in &clients {
            if cancel.is_cancelled() {
                return Err(CoreError::BadRequest("Orphan scan cancelled".into()));
            }
            let adapter = self.build_client_adapter(c).map_err(|err| {
                CoreError::BadRequest(format!(
                    "Orphan scan aborted (fail-closed): download client '{}' could not be initialized: {}",
                    c.name,
                    redact_secrets_in_text(&format!("{err:#}"))
                ))
            })?;
            let mut items = match tokio::select! {
                _ = cancel.cancelled() => return Err(CoreError::BadRequest("Orphan scan cancelled".into())),
                res = tokio::time::timeout(ORPHAN_CLIENT_POLL_TIMEOUT, adapter.list_queue()) => res,
            } {
                Ok(Ok(items)) => items,
                Ok(Err(err)) => {
                    return Err(CoreError::BadRequest(format!(
                        "Orphan scan aborted (fail-closed): download client '{}' is unreachable: {}",
                        c.name,
                        redact_secrets_in_text(&format!("{err:#}"))
                    )));
                }
                Err(_) => {
                    return Err(CoreError::BadRequest(format!(
                        "Orphan scan aborted (fail-closed): download client '{}' timed out after {}s",
                        c.name,
                        ORPHAN_CLIENT_POLL_TIMEOUT.as_secs()
                    )));
                }
            };

            let cid_str = c.id.to_string();
            let client_type = c.client_type.parse::<DownloadClientType>().ok();
            let supports_list_files =
                client_type.is_some_and(|ct| client_capabilities(ct).supports_list_files);

            for item in &mut items {
                apply_mapped_path(&c.base_url, &cid_str, item, &mappings);
                let base_opt = item
                    .mapped_output_path
                    .as_deref()
                    .or(item.remote_output_path.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from);
                let Some(base_path) = base_opt else {
                    continue;
                };

                // Record non-shared-root leaf path directly; for shared-root items (NoSubfolder)
                // or any path equal to / ancestor of a scan root, fetch exact `TorrentFileEntry`
                // paths so unrelated siblings aren't masked while every active file IS protected.
                let base_overlaps_scan_root =
                    scan_roots.iter().any(|sr| paths_overlap(&base_path, sr));
                let base_is_root_or_ancestor = scan_roots
                    .iter()
                    .any(|sr| is_equal_or_ancestor_norm(&base_path, sr));
                if !item.output_path_is_shared_root && !base_is_root_or_ancestor {
                    active_paths.push(base_path.clone());
                }
                let needs_file_list = item.output_path_is_shared_root || base_is_root_or_ancestor;
                if supports_list_files
                    && base_overlaps_scan_root
                    && !item.is_metadata_stalled
                    && needs_file_list
                {
                    let files = match tokio::select! {
                        _ = cancel.cancelled() => return Err(CoreError::BadRequest("Orphan scan cancelled".into())),
                        res = tokio::time::timeout(ORPHAN_CLIENT_POLL_TIMEOUT, adapter.list_files(&item.external_id)) => res,
                    } {
                        Ok(Ok(f)) => f,
                        Ok(Err(err)) => {
                            return Err(CoreError::BadRequest(format!(
                                "Orphan scan aborted (fail-closed): failed listing files for '{}' on client '{}': {}",
                                item.title,
                                c.name,
                                redact_secrets_in_text(&format!("{err:#}"))
                            )));
                        }
                        Err(_) => {
                            return Err(CoreError::BadRequest(format!(
                                "Orphan scan aborted (fail-closed): timed out listing files for '{}' on client '{}'",
                                item.title, c.name
                            )));
                        }
                    };
                    if files.is_empty() {
                        if let Some(joined) =
                            join_client_file_path(&base_path, item.title.trim())
                            && !scan_roots
                                .iter()
                                .any(|sr| is_equal_or_ancestor_norm(&joined, sr))
                        {
                            active_paths.push(joined);
                        }
                    } else {
                        for entry in files {
                            if let Some(joined) = join_client_file_path(&base_path, &entry.path) {
                                active_paths.push(joined);
                            }
                        }
                    }
                } else if needs_file_list
                    && !item.title.trim().is_empty()
                    && let Some(joined) = join_client_file_path(&base_path, item.title.trim())
                    && !scan_roots
                        .iter()
                        .any(|sr| is_equal_or_ancestor_norm(&joined, sr))
                {
                    // Protect metadata-stalled or non-file-listable shared-root items by title.
                    active_paths.push(joined);
                }
            }
        }

        let active_tracked_titles: HashSet<String> = active_tds
            .into_iter()
            .map(|td| normalize_match_title(&td.release_title))
            .filter(|s| !s.is_empty())
            .collect();

        Ok(ActiveClientSnapshot {
            clients_checked: clients.len(),
            active_paths,
            active_tracked_titles,
        })
    }

    /// Returns the latest cached orphan scan report alongside candidate roots and config (ReadDb only).
    /// Clears the cached orphan scan report when scan roots change and emits
    /// `DomainEvent::HealthUpdated` when scan roots or health threshold change.
    pub async fn on_orphan_config_changed(&self, roots_changed: bool, threshold_changed: bool) {
        if roots_changed {
            let mut guard = self.orphan_report_cache.write().await;
            *guard = None;
        }
        if roots_changed || threshold_changed {
            self.events.publish(DomainEvent::HealthUpdated);
        }
    }

    pub async fn get_orphan_report_snapshot(&self) -> Result<OrphanReportSnapshot, CoreError> {
        let auto_cfg: AutomationSettings = self
            .config_store
            .get_json(CONFIG_KEY_AUTOMATION)
            .await?
            .map(|(_, v)| v)
            .unwrap_or_default();
        let media_cfg = load_media_management_config(&self.config_store).await?;
        let candidates = self
            .discover_orphan_root_candidates(&auto_cfg.orphan_scan_roots)
            .await?;
        let report = self.orphan_report_cache.read().await.clone();
        Ok(OrphanReportSnapshot {
            report,
            candidates,
            orphan_scan_roots: auto_cfg.orphan_scan_roots,
            min_orphan_age_hours: auto_cfg.min_orphan_age_hours,
            orphan_health_threshold_gb: auto_cfg.orphan_health_threshold_gb,
            read_only_mode: media_cfg.read_only_mode,
        })
    }

    /// Executes a fail-closed orphan scan over configured `orphan_scan_roots`, caches the result
    /// in instance-owned `orphan_report_cache`, and emits `DomainEvent::HealthUpdated`.
    pub async fn scan_orphan_downloads(
        &self,
        cancel: CancellationToken,
    ) -> Result<OrphanScanReport, CoreError> {
        let auto_cfg: AutomationSettings = self
            .config_store
            .get_json(CONFIG_KEY_AUTOMATION)
            .await?
            .map(|(_, v)| v)
            .unwrap_or_default();
        let validated_roots = self
            .validate_orphan_scan_roots(&auto_cfg.orphan_scan_roots)
            .await?;
        if validated_roots.is_empty() {
            return Err(CoreError::validation(
                "No orphan scan roots are configured. Add at least one download root first.",
                Some("orphan_scan_roots"),
            ));
        }

        let canon_roots: Vec<PathBuf> = validated_roots.iter().map(|(_, p)| p.clone()).collect();
        let snapshot = self
            .snapshot_healthy_clients_and_active_paths(&canon_roots, &cancel)
            .await?;

        let protected = self.load_protected_paths().await?;
        let min_age_hours = auto_cfg.min_orphan_age_hours.max(6);
        let now_utc = Utc::now();
        let cancel_bg = cancel.clone();
        let roots_for_bg = validated_roots.clone();
        let active_paths_bg = snapshot.active_paths;
        let active_titles_bg = snapshot.active_tracked_titles;

        let entries = tokio::task::spawn_blocking(move || -> Result<Vec<OrphanEntryView>, CoreError> {
            let canon_protected = canonicalize_protected_paths_sync(&protected);
            // Canonicalize active paths where present on disk so bind-mount / symlink aliases match.
            let mut expanded_active: Vec<PathBuf> = Vec::with_capacity(active_paths_bg.len() * 2);
            for ap in active_paths_bg {
                if let Ok(c) = std::fs::canonicalize(&ap)
                    && c != ap
                {
                    expanded_active.push(c);
                }
                expanded_active.push(ap);
            }

            let mut out: Vec<OrphanEntryView> = Vec::new();
            for (_display_root, canon_root) in &roots_for_bg {
                if cancel_bg.is_cancelled() {
                    return Err(CoreError::BadRequest("Orphan scan cancelled".into()));
                }
                collect_orphans_in_dir(
                    canon_root,
                    canon_root,
                    &expanded_active,
                    &active_titles_bg,
                    &canon_protected,
                    min_age_hours,
                    now_utc,
                    &cancel_bg,
                    &mut out,
                )?;
            }
            out.sort_by(|a, b| {
                b.reclaimable_bytes
                    .cmp(&a.reclaimable_bytes)
                    .then_with(|| b.size_bytes.cmp(&a.size_bytes))
                    .then_with(|| a.path.cmp(&b.path))
            });
            Ok(out)
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("orphan scan task panicked: {e}")))??;

        let total_size_bytes: u64 = entries.iter().map(|e| e.size_bytes).sum();
        let total_reclaimable_bytes: u64 = entries.iter().map(|e| e.reclaimable_bytes).sum();
        let total_hardlinked_entries = entries.iter().filter(|e| e.is_hardlinked).count();

        let report = OrphanScanReport {
            scanned_at: now_utc,
            scan_roots: validated_roots.into_iter().map(|(raw, _)| raw).collect(),
            clients_checked: snapshot.clients_checked,
            min_orphan_age_hours: min_age_hours,
            entries,
            total_size_bytes,
            total_reclaimable_bytes,
            total_hardlinked_entries,
        };

        {
            let mut guard = self.orphan_report_cache.write().await;
            *guard = Some(report.clone());
        }
        self.events.publish(DomainEvent::HealthUpdated);
        Ok(report)
    }
}

/// Matches a filename against normalized non-terminal `tracked_downloads.release_title` values,
/// checking both the full name and the stem without common media/archive/sidecar extensions.
pub(super) fn filename_matches_tracked_title(name: &str, active_titles: &HashSet<String>) -> bool {
    if active_titles.is_empty() {
        return false;
    }
    let norm_full = normalize_match_title(name);
    if !norm_full.is_empty() && active_titles.contains(&norm_full) {
        return true;
    }
    let p = Path::new(name);
    if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
        let lower_ext = ext.to_ascii_lowercase();
        if matches!(
            lower_ext.as_str(),
            "mkv"
                | "mp4"
                | "avi"
                | "ts"
                | "m2ts"
                | "mov"
                | "wmv"
                | "webm"
                | "iso"
                | "rar"
                | "zip"
                | "7z"
                | "srt"
                | "sub"
                | "idx"
                | "nfo"
                | "part"
        ) && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
        {
            let norm_stem = normalize_match_title(stem);
            if !norm_stem.is_empty() && active_titles.contains(&norm_stem) {
                return true;
            }
        }
    }
    false
}

/// Returns `true` if any descendant inside `dir` matches a non-terminal tracked download title.
/// Does not follow symlinks.
pub(super) fn dir_contains_tracked_title(
    dir: &Path,
    active_titles: &HashSet<String>,
    cancel: &CancellationToken,
) -> Result<bool, CoreError> {
    if active_titles.is_empty() {
        return Ok(false);
    }
    for dent in WalkDir::new(dir).follow_links(false).min_depth(1) {
        if cancel.is_cancelled() {
            return Err(CoreError::BadRequest("Orphan scan cancelled".into()));
        }
        let Ok(d) = dent else {
            continue;
        };
        let Some(name) = d.file_name().to_str() else {
            continue;
        };
        if filename_matches_tracked_title(name, active_titles) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
fn collect_orphans_in_dir(
    scan_root: &Path,
    dir: &Path,
    active_paths: &[PathBuf],
    active_titles: &HashSet<String>,
    protected: &ProtectedPaths,
    min_age_hours: i32,
    now_utc: DateTime<Utc>,
    cancel: &CancellationToken,
    out: &mut Vec<OrphanEntryView>,
) -> Result<(), CoreError> {
    let rd = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(_) => return Ok(()),
    };

    for entry_res in rd {
        if cancel.is_cancelled() {
            return Err(CoreError::BadRequest("Orphan scan cancelled".into()));
        }
        if out.len() >= MAX_ORPHAN_ENTRIES_PER_REPORT {
            break;
        }
        let Ok(entry) = entry_res else {
            continue;
        };
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        let ft = meta.file_type();
        // Invariant 4: never follow or flag symlinks or special files (FIFO/socket/device).
        if ft.is_symlink() || (!ft.is_file() && !ft.is_dir()) {
            continue;
        }
        if check_protected_overlap(&path, protected).is_err() {
            continue;
        }

        // Invariant 3a: exclude active client paths. If a directory *contains* an active path
        // (e.g. category folder `/downloads/movies`), descend into it rather than flagging it.
        let is_active_or_inside_active = active_paths
            .iter()
            .any(|ap| is_equal_or_ancestor_norm(ap, &path));
        if is_active_or_inside_active {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        if name.is_empty() || name.starts_with('.') {
            continue;
        }
        // Invariant 3b: defense-in-depth exclusion for non-terminal tracked_downloads titles.
        if filename_matches_tracked_title(&name, active_titles) {
            continue;
        }
        // If a directory *contains* an active path or a non-terminal tracked_downloads child
        // (e.g. inactive category subfolder `/downloads/movies`), descend rather than rolling it up.
        if ft.is_dir()
            && (active_paths
                .iter()
                .any(|ap| is_equal_or_ancestor_norm(&path, ap))
                || dir_contains_tracked_title(&path, active_titles, cancel)?)
        {
            collect_orphans_in_dir(
                scan_root,
                &path,
                active_paths,
                active_titles,
                protected,
                min_age_hours,
                now_utc,
                cancel,
                out,
            )?;
            continue;
        }

        // Invariant 3c + 4 + 5: compute recursive newest mtime, symlink presence, and nlink bytes.
        let Some(stats) = inspect_entry_stats(&path, &meta, cancel)? else {
            continue;
        };
        let age_hours = (now_utc - stats.newest_mtime).num_hours();
        if age_hours < i64::from(min_age_hours) {
            continue;
        }

        out.push(OrphanEntryView {
            path: path.to_string_lossy().to_string(),
            scan_root: scan_root.to_string_lossy().to_string(),
            name,
            kind: if ft.is_dir() {
                OrphanEntryKind::Directory
            } else {
                OrphanEntryKind::File
            },
            size_bytes: stats.size_bytes,
            reclaimable_bytes: stats.reclaimable_bytes,
            file_count: stats.file_count,
            hardlinked_file_count: stats.hardlinked_file_count,
            is_hardlinked: stats.hardlinked_file_count > 0 && stats.reclaimable_bytes == 0,
            modified_at: stats.newest_mtime,
            age_hours,
        });
    }
    Ok(())
}

pub(super) struct EntryStats {
    pub size_bytes: u64,
    pub reclaimable_bytes: u64,
    pub file_count: u64,
    pub hardlinked_file_count: u64,
    pub newest_mtime: DateTime<Utc>,
}

/// Inspects a candidate regular file or directory without following symlinks.
/// Returns `Ok(None)` if the entry contains symlinks or special files (refused for safety).
pub(super) fn inspect_entry_stats(
    path: &Path,
    root_meta: &std::fs::Metadata,
    cancel: &CancellationToken,
) -> Result<Option<EntryStats>, CoreError> {
    let mut newest_sys: SystemTime = root_meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    if root_meta.is_file() {
        let len = root_meta.len();
        let nlink = file_nlink(root_meta);
        let (reclaimable, hardlinked) = if nlink > 1 { (0, 1) } else { (len, 0) };
        return Ok(Some(EntryStats {
            size_bytes: len,
            reclaimable_bytes: reclaimable,
            file_count: 1,
            hardlinked_file_count: hardlinked,
            newest_mtime: DateTime::<Utc>::from(newest_sys),
        }));
    }

    let mut size_bytes = 0u64;
    let mut reclaimable_bytes = 0u64;
    let mut file_count = 0u64;
    let mut hardlinked_file_count = 0u64;
    #[cfg(unix)]
    let mut inodes: HashMap<(u64, u64), (u64, u64, u64)> = HashMap::new();

    for dent in WalkDir::new(path).follow_links(false) {
        if cancel.is_cancelled() {
            return Err(CoreError::BadRequest("Orphan scan cancelled".into()));
        }
        let Ok(d) = dent else {
            return Ok(None);
        };
        let Ok(m) = std::fs::symlink_metadata(d.path()) else {
            return Ok(None);
        };
        let ft = m.file_type();
        if ft.is_symlink() || (!ft.is_file() && !ft.is_dir()) {
            return Ok(None);
        }
        if let Ok(mt) = m.modified()
            && mt > newest_sys
        {
            newest_sys = mt;
        }
        if ft.is_file() {
            let len = m.len();
            file_count = file_count.saturating_add(1);
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let key = (m.dev(), m.ino());
                let nlink = m.nlink();
                let entry = inodes.entry(key).or_insert((len, nlink, 0));
                entry.2 = entry.2.saturating_add(1);
            }
            #[cfg(not(unix))]
            {
                size_bytes = size_bytes.saturating_add(len);
                if file_nlink(&m) > 1 {
                    hardlinked_file_count = hardlinked_file_count.saturating_add(1);
                } else {
                    reclaimable_bytes = reclaimable_bytes.saturating_add(len);
                }
            }
        }
    }

    #[cfg(unix)]
    {
        // Count each unique `(dev, ino)` once in `size_bytes`. An inode is only externally
        // hardlinked (0 reclaimable bytes) when more links exist than appear inside this entry.
        for (len, nlink, seen_count) in inodes.into_values() {
            size_bytes = size_bytes.saturating_add(len);
            if nlink > seen_count {
                hardlinked_file_count = hardlinked_file_count.saturating_add(1);
            } else {
                reclaimable_bytes = reclaimable_bytes.saturating_add(len);
            }
        }
    }

    Ok(Some(EntryStats {
        size_bytes,
        reclaimable_bytes,
        file_count,
        hardlinked_file_count,
        newest_mtime: DateTime::<Utc>::from(newest_sys),
    }))
}
