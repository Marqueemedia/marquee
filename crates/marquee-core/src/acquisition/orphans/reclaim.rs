//! Manual 1-click orphan `/downloads` reclaimer with pre-delete live client re-verification.
//!
//! Owns `AcquisitionService::delete_selected_orphans`: validates requested paths against opted-in
//! `orphan_scan_roots`, enforces `read_only_mode == false`, re-runs the 100%-healthy client queue
//! snapshot immediately before unlinking, and removes verified orphans via `spawn_blocking`.
//! Does *not* run unattended or mutate library root folders.
//! Invariants: strict `ensure_within_root` confinement, symlink/special-file refusal, and
//! recursive `min_orphan_age_hours` re-check immediately prior to unlink.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use chrono::Utc;
use tokio_util::sync::CancellationToken;

use crate::acquisition::AcquisitionService;
use crate::acquisition::cdh::discovery::validate_output_path_safety;
use crate::acquisition::cdh::normalize_match_title;
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::media_fs::{ensure_within_root, load_media_management_config};
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

use super::scanner::{inspect_entry_stats, normalize_path_key, paths_overlap};
use super::{OrphanDeleteFailure, OrphanDeleteOutcome};

const MAX_DELETE_PATHS: usize = 500;

impl AcquisitionService {
    /// Deletes caller-selected orphan files/directories after re-verifying all 6 fail-closed
    /// safety invariants against live download client queues and non-terminal DB rows.
    pub async fn delete_selected_orphans(
        &self,
        raw_paths: Vec<String>,
    ) -> Result<OrphanDeleteOutcome, CoreError> {
        if raw_paths.is_empty() {
            return Err(CoreError::validation(
                "paths must contain at least one orphan path to delete",
                Some("paths"),
            ));
        }
        if raw_paths.len() > MAX_DELETE_PATHS {
            return Err(CoreError::validation(
                format!("paths must contain at most {MAX_DELETE_PATHS} entries"),
                Some("paths"),
            ));
        }

        let media_cfg = load_media_management_config(&self.config_store).await?;
        if media_cfg.read_only_mode {
            return Err(CoreError::Forbidden(
                "Cannot delete orphaned downloads while Read-Only Safe Mode is active".to_string(),
            ));
        }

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
                "No orphan scan roots are configured",
                Some("orphan_scan_roots"),
            ));
        }
        let canon_roots: Vec<PathBuf> = validated_roots.iter().map(|(_, p)| p.clone()).collect();

        // Validate and deduplicate requested paths before polling clients.
        let mut dedup_paths: Vec<PathBuf> = Vec::with_capacity(raw_paths.len());
        let mut seen = HashSet::new();
        for raw in raw_paths {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.len() > 4096 || trimmed.chars().any(char::is_control) {
                return Err(CoreError::validation(
                    "Each orphan path must be non-empty, <= 4096 chars, and free of control characters",
                    Some("paths"),
                ));
            }
            let p = PathBuf::from(trimmed);
            if !p.is_absolute()
                || p.components()
                    .any(|c| matches!(c, Component::ParentDir))
            {
                return Err(CoreError::validation(
                    format!("Orphan path '{trimmed}' must be a clean absolute path without '..'"),
                    Some("paths"),
                ));
            }
            let key = normalize_path_key(&p);
            if seen.insert(key) {
                dedup_paths.push(p);
            }
        }

        // Pre-delete 100%-healthy live client snapshot gate.
        let cancel = CancellationToken::new();
        let snapshot = self
            .snapshot_healthy_clients_and_active_paths(&canon_roots, &cancel)
            .await?;
        let protected = self.load_protected_paths().await?;
        let min_age_hours = auto_cfg.min_orphan_age_hours.max(6);
        let data_dir = self.data_dir.clone();
        let now_utc = Utc::now();

        let outcome = tokio::task::spawn_blocking(move || -> OrphanDeleteOutcome {
            let mut expanded_active: Vec<PathBuf> =
                Vec::with_capacity(snapshot.active_paths.len() * 2);
            for ap in snapshot.active_paths {
                if let Ok(c) = std::fs::canonicalize(&ap)
                    && c != ap
                {
                    expanded_active.push(c);
                }
                expanded_active.push(ap);
            }

            let mut deleted_paths = Vec::new();
            let mut freed_bytes = 0u64;
            let mut unlinked_bytes = 0u64;
            let mut failed = Vec::new();

            for candidate in dedup_paths {
                let display = candidate.to_string_lossy().to_string();

                // 1. Confine strictly within one of the configured scan roots (and never equal to it).
                let confined = canon_roots.iter().find_map(|root| {
                    let resolved = ensure_within_root(root, &candidate).ok()?;
                    (normalize_path_key(&resolved) != normalize_path_key(root)).then_some(resolved)
                });
                let Some(resolved) = confined else {
                    failed.push(OrphanDeleteFailure {
                        path: display,
                        reason: "Path is outside configured orphan scan roots or equals a scan root"
                            .to_string(),
                    });
                    continue;
                };

                // 2. Output path & protected-root safety checks.
                if let Err(err) = validate_output_path_safety(&resolved, data_dir.as_deref()) {
                    failed.push(OrphanDeleteFailure {
                        path: display,
                        reason: err.to_string(),
                    });
                    continue;
                }
                let overlaps_protected = protected
                    .root_folders
                    .iter()
                    .any(|rf| paths_overlap(&resolved, rf))
                    || protected
                        .recycle_bin
                        .as_ref()
                        .is_some_and(|rb| paths_overlap(&resolved, rb))
                    || protected
                        .data_dir
                        .as_ref()
                        .is_some_and(|dd| paths_overlap(&resolved, dd));
                if overlaps_protected {
                    failed.push(OrphanDeleteFailure {
                        path: display,
                        reason: "Refusing to delete path overlapping protected library, recycle bin, or data directory".to_string(),
                    });
                    continue;
                }

                // 3. Re-verify no overlap with active client paths or non-terminal tracked titles.
                if expanded_active
                    .iter()
                    .any(|ap| paths_overlap(&resolved, ap))
                {
                    failed.push(OrphanDeleteFailure {
                        path: display,
                        reason: "Path is now referenced by an active download client item"
                            .to_string(),
                    });
                    continue;
                }
                let name_norm = resolved
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(normalize_match_title)
                    .unwrap_or_default();
                if !name_norm.is_empty() && snapshot.active_tracked_titles.contains(&name_norm) {
                    failed.push(OrphanDeleteFailure {
                        path: display,
                        reason: "Path matches an active non-terminal tracked download".to_string(),
                    });
                    continue;
                }

                // 4. Inspect metadata without following symlinks and re-check age + nlink stats.
                let meta = match std::fs::symlink_metadata(&resolved) {
                    Ok(m) => m,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        deleted_paths.push(display);
                        continue;
                    }
                    Err(e) => {
                        failed.push(OrphanDeleteFailure {
                            path: display,
                            reason: format!("Failed reading metadata: {e}"),
                        });
                        continue;
                    }
                };
                if meta.file_type().is_symlink() || (!meta.is_file() && !meta.is_dir()) {
                    failed.push(OrphanDeleteFailure {
                        path: display,
                        reason: "Refusing to delete symlink or special file".to_string(),
                    });
                    continue;
                }
                let stats = match inspect_entry_stats(&resolved, &meta, &cancel) {
                    Ok(Some(s)) => s,
                    Ok(None) => {
                        failed.push(OrphanDeleteFailure {
                            path: display,
                            reason: "Refusing to delete directory containing symlinks or special files".to_string(),
                        });
                        continue;
                    }
                    Err(e) => {
                        failed.push(OrphanDeleteFailure {
                            path: display,
                            reason: e.to_string(),
                        });
                        continue;
                    }
                };
                if (now_utc - stats.newest_mtime).num_hours() < i64::from(min_age_hours) {
                    failed.push(OrphanDeleteFailure {
                        path: display,
                        reason: format!(
                            "Entry was modified within the {min_age_hours}h orphan grace period"
                        ),
                    });
                    continue;
                }

                // 5. Perform unlink / recursive remove.
                let rm_res = if meta.is_dir() {
                    std::fs::remove_dir_all(&resolved)
                } else {
                    std::fs::remove_file(&resolved)
                };
                match rm_res {
                    Ok(()) => {
                        freed_bytes = freed_bytes.saturating_add(stats.reclaimable_bytes);
                        unlinked_bytes = unlinked_bytes.saturating_add(stats.size_bytes);
                        deleted_paths.push(display);
                    }
                    Err(e) => {
                        failed.push(OrphanDeleteFailure {
                            path: display,
                            reason: format!("Failed deleting path: {e}"),
                        });
                    }
                }
            }

            OrphanDeleteOutcome {
                deleted_paths,
                freed_bytes,
                unlinked_bytes,
                failed,
            }
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("orphan delete task panicked: {e}")))?;

        // Prune deleted paths from the cached report so UI & /system/health update immediately.
        if !outcome.deleted_paths.is_empty() {
            let deleted_keys: HashSet<String> = outcome
                .deleted_paths
                .iter()
                .map(|p| normalize_path_key(Path::new(p)))
                .collect();
            let mut guard = self.orphan_report_cache.write().await;
            if let Some(ref mut report) = *guard {
                report
                    .entries
                    .retain(|e| !deleted_keys.contains(&normalize_path_key(Path::new(&e.path))));
                report.total_size_bytes = report.entries.iter().map(|e| e.size_bytes).sum();
                report.total_reclaimable_bytes =
                    report.entries.iter().map(|e| e.reclaimable_bytes).sum();
                report.total_hardlinked_entries =
                    report.entries.iter().filter(|e| e.is_hardlinked).count();
            }
            drop(guard);
            self.events.publish(DomainEvent::HealthUpdated);
        }

        Ok(outcome)
    }
}
