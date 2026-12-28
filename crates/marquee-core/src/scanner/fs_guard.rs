//! Filesystem mount, sentinel-entry, recycle-bin, and mass-prune safety guards for scans.
//!
//! Owns `TargetFsStatus`, `TargetScanFsResolution`, `check_roots_empty`,
//! `resolve_target_scan_fs`, and `ScannerService::probe_mass_prune_circuit_breaker`.
//! Does *not* own directory file walking (`scanner::discovery`) or DB pruning (`scanner::persistence`).
//! Invariants: runs blocking FS probes on `spawn_blocking`, treats root enumeration errors and
//! sentinel-only mountpoints as empty to prevent mass pruning, and classifies non-`NotFound` OS
//! errors as `Inaccessible` rather than missing.

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::error::CoreError;
use marquee_db::entities::media_files;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};

use crate::media_fs::{is_within_recycle_bin, resolve_target_dir};

use super::library_scan::LibraryScanContext;
use super::types::LibraryScanReport;
use super::{SCAN_DB_BATCH_CHUNK, ScannerService};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum TargetFsStatus {
    Present,
    NotFound,
    Inaccessible(String),
}

pub(super) struct TargetScanFsResolution {
    pub(super) target_dir: PathBuf,
    pub(super) root_is_empty: bool,
    pub(super) target_status: TargetFsStatus,
}

fn is_root_sentinel_entry(
    entry_name: &str,
    entry_path: &Path,
    root_path: &Path,
    recycle_bin: Option<&Path>,
) -> bool {
    let trimmed = entry_name.trim();
    if trimmed.is_empty() || trimmed.starts_with('.') {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "lost+found"
            | "@eadir"
            | "@recycle"
            | "@recently-snapshot"
            | "@transcode"
            | "@__thumb"
            | "@tmp"
            | "@sharesnap"
            | "~snapshot"
            | "#recycle"
            | "$recycle.bin"
            | "system volume information"
            | "thumbs.db"
            | "desktop.ini"
    ) {
        return true;
    }
    if let Some(bin) = recycle_bin {
        if is_within_recycle_bin(entry_path, Some(bin)) {
            return true;
        }
        if let (Some(bin_parent), Some(bin_name)) = (bin.parent(), bin.file_name()) {
            let same_parent = bin_parent == root_path
                || matches!(
                    (
                        std::fs::canonicalize(bin_parent),
                        std::fs::canonicalize(root_path),
                    ),
                    (Ok(bp), Ok(rp)) if bp == rp
                );
            if same_parent && entry_path.file_name() == Some(bin_name) {
                return true;
            }
        }
    }
    false
}

fn root_has_only_sentinel_or_no_entries(root_path: &Path, recycle_bin: Option<&Path>) -> bool {
    let Ok(rd) = std::fs::read_dir(root_path) else {
        return true;
    };
    for entry_res in rd {
        let Ok(entry) = entry_res else {
            // Read error while enumerating root -> treat as degraded/empty to prevent pruning.
            return true;
        };
        let entry_path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !is_root_sentinel_entry(&name_str, &entry_path, root_path, recycle_bin) {
            return false;
        }
    }
    true
}

/// Batch-check whether each root folder is empty or contains only OS/NAS sentinel entries
/// once per library scan so individual target scans avoid repeating `read_dir` on NFS/SMB mounts.
pub(super) async fn check_roots_empty(
    roots: Vec<(i64, PathBuf)>,
    recycle_bin: Option<PathBuf>,
) -> Result<HashMap<i64, bool>, CoreError> {
    if roots.is_empty() {
        return Ok(HashMap::new());
    }
    tokio::task::spawn_blocking(move || {
        let mut out = HashMap::with_capacity(roots.len());
        for (rf_id, rf_path) in roots {
            let empty = root_has_only_sentinel_or_no_entries(&rf_path, recycle_bin.as_deref());
            out.insert(rf_id, empty);
        }
        out
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("Root emptiness probe panicked: {e}")))
}

/// Live root-emptiness check executed on `spawn_blocking` (used dynamically before pruning
/// when a previously non-empty root appears empty mid-scan).
pub(super) async fn check_root_empty_live(
    root_path: PathBuf,
    recycle_bin: Option<PathBuf>,
) -> Result<bool, CoreError> {
    tokio::task::spawn_blocking(move || {
        root_has_only_sentinel_or_no_entries(&root_path, recycle_bin.as_deref())
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("Live root emptiness probe panicked: {e}")))
}

pub(super) async fn resolve_target_scan_fs(
    root_path: PathBuf,
    target_folder_rel: String,
    recycle_bin: Option<PathBuf>,
    cached_root_is_empty: Option<bool>,
) -> Result<TargetScanFsResolution, CoreError> {
    tokio::task::spawn_blocking(move || {
        let root_meta = match std::fs::metadata(&root_path) {
            Ok(m) if m.is_dir() => m,
            Ok(_) => {
                return Ok(TargetScanFsResolution {
                    target_dir: root_path.join(&target_folder_rel),
                    root_is_empty: true,
                    target_status: TargetFsStatus::Inaccessible(format!(
                        "root folder '{}' is not a directory",
                        root_path.display()
                    )),
                });
            }
            Err(e) => {
                return Ok(TargetScanFsResolution {
                    target_dir: root_path.join(&target_folder_rel),
                    root_is_empty: true,
                    target_status: TargetFsStatus::Inaccessible(format!(
                        "root folder '{}': {e}",
                        root_path.display()
                    )),
                });
            }
        };
        let _ = root_meta;

        let target_dir = match resolve_target_dir(&root_path, &target_folder_rel) {
            Ok(dir) => dir,
            Err(err) => {
                let msg = err.to_string();
                if msg.contains("cannot be inspected:") || msg.contains("is not accessible:") {
                    return Ok(TargetScanFsResolution {
                        target_dir: root_path.join(&target_folder_rel),
                        root_is_empty: root_has_only_sentinel_or_no_entries(
                            &root_path,
                            recycle_bin.as_deref(),
                        ),
                        target_status: TargetFsStatus::Inaccessible(msg),
                    });
                }
                return Err(err);
            }
        };

        let target_status = match std::fs::metadata(&target_dir) {
            Ok(_) => TargetFsStatus::Present,
            Err(e) if e.kind() == ErrorKind::NotFound => TargetFsStatus::NotFound,
            Err(e) => TargetFsStatus::Inaccessible(format!(
                "target path '{}': {e}",
                target_dir.display()
            )),
        };

        // Always re-probe root emptiness live on `NotFound` / `Inaccessible` so a clean mid-scan
        // NAS/SMB unmount can never rely on a stale `Some(false)` snapshot from scan start.
        let root_is_empty = if target_status != TargetFsStatus::Present {
            root_has_only_sentinel_or_no_entries(&root_path, recycle_bin.as_deref())
        } else {
            cached_root_is_empty.unwrap_or_else(|| {
                root_has_only_sentinel_or_no_entries(&root_path, recycle_bin.as_deref())
            })
        };

        Ok::<_, CoreError>(TargetScanFsResolution {
            target_dir,
            root_is_empty,
            target_status,
        })
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("Scan dir resolution panicked: {e}")))?
}

impl ScannerService {
    /// Library-level mass-prune circuit breaker: for any root folder owning >= 5
    /// targets with existing `media_files`, probe expected target paths before
    /// scanning. If >= 80% appear missing/inaccessible in a single pass, disable
    /// pruning for that root folder so a degraded/unmounted NAS share cannot wipe
    /// or unmonitor the library.
    pub(super) async fn probe_mass_prune_circuit_breaker(
        &self,
        ctx: &LibraryScanContext,
        report: &mut LibraryScanReport,
    ) -> Result<HashSet<i64>, CoreError> {
        const MIN_TARGETS_FOR_BREAKER: usize = 5;
        const MISSING_THRESHOLD_PCT: usize = 80;

        let target_ids: Vec<i64> = ctx.targets.iter().map(|t| t.id).collect();
        let targets_with_files: HashSet<i64> = {
            let conn = self.db.read().conn();
            let mut with_files = HashSet::new();
            for chunk in target_ids.chunks(SCAN_DB_BATCH_CHUNK) {
                let rows: Vec<i64> = media_files::Entity::find()
                    .select_only()
                    .column(media_files::Column::VersionTargetId)
                    .filter(media_files::Column::VersionTargetId.is_in(chunk.to_vec()))
                    .into_tuple()
                    .all(conn)
                    .await?;
                with_files.extend(rows);
            }
            with_files
        };

        let rf_path_by_id: HashMap<i64, String> = ctx
            .root_folders
            .iter()
            .map(|rf| (rf.id, rf.path.clone()))
            .collect();
        let mut by_root: HashMap<i64, Vec<String>> = HashMap::new();
        for t in &ctx.targets {
            if targets_with_files.contains(&t.id) {
                by_root
                    .entry(t.root_folder_id)
                    .or_default()
                    .push(t.folder_path.clone());
            }
        }

        let probe_specs: Vec<(i64, String, Vec<String>)> = by_root
            .into_iter()
            .filter(|(_, folders)| folders.len() >= MIN_TARGETS_FOR_BREAKER)
            .filter_map(|(rf_id, folders)| {
                rf_path_by_id
                    .get(&rf_id)
                    .map(|rf_path| (rf_id, rf_path.clone(), folders))
            })
            .collect();

        if probe_specs.is_empty() {
            return Ok(HashSet::new());
        }

        let tripped = tokio::task::spawn_blocking(move || {
            let mut tripped_roots = Vec::new();
            for (rf_id, rf_path, folders) in probe_specs {
                let total = folders.len();
                let root = Path::new(&rf_path);
                let mut missing_or_error = 0usize;
                for folder_rel in &folders {
                    let accessible = resolve_target_dir(root, folder_rel)
                        .ok()
                        .and_then(|dir| std::fs::metadata(&dir).ok())
                        .is_some();
                    if !accessible {
                        missing_or_error += 1;
                    }
                }
                if missing_or_error.saturating_mul(100)
                    >= total.saturating_mul(MISSING_THRESHOLD_PCT)
                {
                    tripped_roots.push((rf_id, rf_path, missing_or_error, total));
                }
            }
            tripped_roots
        })
        .await
        .map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Mass-prune circuit breaker probe panicked: {e}"
            ))
        })?;

        let mut prune_disabled_roots = HashSet::new();
        for (rf_id, rf_path, missing_count, total) in tripped {
            tracing::error!(
                library_id = ctx.library.id,
                library = %ctx.library.name,
                root_folder_id = rf_id,
                root_folder = %rf_path,
                missing_targets = missing_count,
                total_targets_with_files = total,
                "mass-prune circuit breaker tripped: >= 80% of targets with media files appear missing or inaccessible; disabling pruning for this root folder"
            );
            report.warnings.push(format!(
                "Mass-prune circuit breaker tripped for root folder '{rf_path}': {missing_count}/{total} targets with media files appear missing or inaccessible; pruning disabled for safety"
            ));
            prune_disabled_roots.insert(rf_id);
        }

        Ok(prune_disabled_roots)
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn resolve_target_scan_fs_ignores_mountpoint_sentinels_and_recycle_bin() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("nas-movies");
        std::fs::create_dir_all(&root).unwrap();

        // Populate mountpoint with only OS/NAS sentinel entries and an in-root recycle bin.
        std::fs::create_dir_all(root.join("lost+found")).unwrap();
        std::fs::create_dir_all(root.join("@eaDir")).unwrap();
        std::fs::create_dir_all(root.join("#recycle")).unwrap();
        std::fs::create_dir_all(root.join("@Recycle")).unwrap();
        std::fs::create_dir_all(root.join(".marquee-trash")).unwrap();
        std::fs::write(root.join(".keep"), b"").unwrap();
        std::fs::write(root.join(".gitkeep"), b"").unwrap();
        std::fs::write(root.join(".DS_Store"), b"").unwrap();
        std::fs::write(root.join("Thumbs.db"), b"").unwrap();

        let res = resolve_target_scan_fs(
            root.clone(),
            "Inception (2010)".to_string(),
            Some(root.join(".marquee-trash")),
            None,
        )
        .await
        .expect("resolved");
        assert!(
            res.root_is_empty,
            "mountpoint containing only sentinel entries and recycle bin must be treated as empty"
        );
        assert_eq!(res.target_status, TargetFsStatus::NotFound);

        // Adding one real media directory marks root non-empty.
        std::fs::create_dir_all(root.join("Interstellar (2014)")).unwrap();
        let res2 = resolve_target_scan_fs(
            root.clone(),
            "Inception (2010)".to_string(),
            Some(root.join(".marquee-trash")),
            None,
        )
        .await
        .expect("resolved");
        assert!(!res2.root_is_empty);
        assert_eq!(res2.target_status, TargetFsStatus::NotFound);

        // On `NotFound`, a stale cached `Some(false)` MUST be ignored so a mid-scan NAS unmount
        // cannot wipe remaining targets.
        let res3 = resolve_target_scan_fs(
            root.clone(),
            "Inception (2010)".to_string(),
            None,
            Some(true),
        )
        .await
        .expect("resolved");
        assert!(!res3.root_is_empty, "NotFound must re-check root emptiness live");

        // Simulate mid-scan unmount leaving only OS/NAS sentinel entries.
        std::fs::remove_dir_all(root.join("Interstellar (2014)")).unwrap();
        std::fs::create_dir_all(root.join("$RECYCLE.BIN")).unwrap();
        std::fs::create_dir_all(root.join("System Volume Information")).unwrap();
        std::fs::create_dir_all(root.join("@__thumb")).unwrap();
        std::fs::write(root.join("desktop.ini"), b"[]").unwrap();
        let res4 = resolve_target_scan_fs(
            root,
            "Inception (2010)".to_string(),
            None,
            Some(false),
        )
        .await
        .expect("resolved");
        assert!(
            res4.root_is_empty,
            "mid-scan unmount with stale Some(false) must detect sentinel-only root live"
        );
    }

    #[tokio::test]
    async fn resolve_target_scan_fs_classifies_non_notfound_os_error_as_inaccessible() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("nas-movies");
        std::fs::create_dir_all(&root).unwrap();
        // Create a regular file where an intermediate path component is expected -> ENOTDIR (not NotFound).
        std::fs::write(root.join("Collection"), b"not-a-dir").unwrap();

        let res = resolve_target_scan_fs(
            root,
            "Collection/Inception (2010)".to_string(),
            None,
            None,
        )
        .await
        .expect("resolved");
        assert!(
            matches!(res.target_status, TargetFsStatus::Inaccessible(_)),
            "non-NotFound OS error must be classified as Inaccessible, got {:?}",
            res.target_status
        );
    }
}
