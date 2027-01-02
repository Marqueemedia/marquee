//! Declarative [`JobSpec`] registry — single source of truth for background job metadata.
//!
//! Owns the canonical registry of all scheduled and on-demand job kinds, their queue classes,
//! default priorities, canonical deduplication keys, default schedule intervals, and RBAC
//! visibility tiers (`Library`, `Queue`, `System`).
//! Does *not* own job execution (`worker.rs`) or handler implementations (owned by each domain).

use marquee_domain::QueueClass;

pub const JOB_HOUSEKEEPING_PRUNING: &str = "housekeeping_pruning";
pub const JOB_MOBILE_CLEANUP: &str = "mobile_cleanup";

pub const DEDUP_CDH: &str = "completed_download_handling";
pub const DEDUP_ORPHAN_DOWNLOADS_AUDIT: &str = "orphan_downloads_audit";
pub const DEDUP_PROCESS_DELAYED_GRABS: &str = "process_delayed_grabs";
pub const DEDUP_RSS_SYNC: &str = "rss_sync";
pub const DEDUP_MISSING_UPGRADE_SWEEP: &str = "missing_upgrade_sweep";
pub const DEDUP_PROWLARR_SYNC: &str = "prowlarr_sync";
pub const DEDUP_COLLECTION_SYNC: &str = "collection_sync";
pub const DEDUP_ANIME_MAPPING_SYNC: &str = "anime_mapping_sync";
pub const DEDUP_IMDB_RATINGS_SYNC: &str = "imdb_ratings_sync";
pub const DEDUP_LIBRARY_SCAN_ALL: &str = "library_scan:all";
pub const DEDUP_CONFIG_BACKUP: &str = "config_backup";
pub const DEDUP_RECYCLE_BIN_CLEANUP: &str = "recycle_bin_cleanup";
pub const DEDUP_SESSION_CLEANUP: &str = "session_cleanup";
pub const DEDUP_AUDIT_LOG_PRUNING: &str = "audit_log_pruning";
pub const DEDUP_HOUSEKEEPING_PRUNING: &str = "housekeeping_pruning";
pub const DEDUP_MOBILE_CLEANUP: &str = "mobile_cleanup";
pub const DEDUP_PROFILE_SYNC: &str = "profile_sync";
pub const DEDUP_METADATA_REFRESH: &str = "metadata_refresh";
pub const DEDUP_ARTWORK_SYNC: &str = "artwork_sync";
pub const DEDUP_PLEX_WATCHLIST_SYNC: &str = "plex_watchlist_sync";
pub const DEDUP_IMPORT_LIST_SYNC_ALL: &str = "import_list_sync_all";
pub const DEDUP_MDBLIST_WATCHLIST_SYNC: &str = "mdblist_watchlist_sync";
pub const DEDUP_TRAKT_WATCHLIST_SYNC: &str = "trakt_watchlist_sync";
pub const DEDUP_WATCH_ACTIVITY_SYNC: &str = "watch_activity_sync";
pub const DEDUP_RETENTION_EVALUATE: &str = "retention_evaluate";
pub const DEDUP_RETENTION_EXECUTE: &str = "retention_execute";
pub const DEDUP_SUBTITLE_BACKLOG_SWEEP: &str = "subtitle_backlog_sweep";

/// Minimum RBAC visibility tier required to inspect a job kind via `/api/v1/jobs` or `/api/v3/command`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobVisibility {
    /// Visible to `library.view` (and `system.settings`).
    Library,
    /// Visible to `queue.view` on Arr v3 (and `system.settings`).
    Queue,
    /// Restricted strictly to `system.settings`.
    System,
}

/// Declarative metadata for a background job kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobSpec {
    pub kind: &'static str,
    pub queue_class: QueueClass,
    pub default_priority: i32,
    pub schedule_dedup_key: Option<&'static str>,
    pub default_interval_secs: Option<i32>,
    pub visibility: JobVisibility,
}

/// Canonical registry of all Marquee background job kinds (scheduled and on-demand).
pub const ALL_JOB_SPECS: &[JobSpec] = &[
    // --- Scheduled system & maintenance tasks ---
    JobSpec {
        kind: "session_cleanup",
        queue_class: QueueClass::Fast,
        default_priority: 0,
        schedule_dedup_key: Some(DEDUP_SESSION_CLEANUP),
        default_interval_secs: Some(3600),
        visibility: JobVisibility::System,
    },
    JobSpec {
        kind: "audit_log_pruning",
        queue_class: QueueClass::Fast,
        default_priority: 0,
        schedule_dedup_key: Some(DEDUP_AUDIT_LOG_PRUNING),
        default_interval_secs: Some(86_400),
        visibility: JobVisibility::System,
    },
    JobSpec {
        kind: JOB_HOUSEKEEPING_PRUNING,
        queue_class: QueueClass::Fast,
        default_priority: 0,
        schedule_dedup_key: Some(DEDUP_HOUSEKEEPING_PRUNING),
        default_interval_secs: Some(86_400),
        visibility: JobVisibility::System,
    },
    JobSpec {
        kind: JOB_MOBILE_CLEANUP,
        queue_class: QueueClass::Fast,
        default_priority: 0,
        schedule_dedup_key: Some(DEDUP_MOBILE_CLEANUP),
        default_interval_secs: Some(3600),
        visibility: JobVisibility::System,
    },
    JobSpec {
        kind: "config_backup",
        queue_class: QueueClass::DiskIo,
        default_priority: 0,
        schedule_dedup_key: Some(DEDUP_CONFIG_BACKUP),
        default_interval_secs: Some(86_400),
        visibility: JobVisibility::System,
    },
    JobSpec {
        kind: "recycle_bin_cleanup",
        queue_class: QueueClass::DiskIo,
        default_priority: 0,
        schedule_dedup_key: Some(DEDUP_RECYCLE_BIN_CLEANUP),
        default_interval_secs: Some(86_400),
        visibility: JobVisibility::System,
    },
    // --- Scheduled acquisition & queue tasks ---
    JobSpec {
        kind: "completed_download_handling",
        queue_class: QueueClass::DiskIo,
        default_priority: 10,
        schedule_dedup_key: Some(DEDUP_CDH),
        default_interval_secs: Some(60),
        visibility: JobVisibility::Queue,
    },
    JobSpec {
        kind: "orphan_downloads_audit",
        queue_class: QueueClass::DiskIo,
        default_priority: -5,
        schedule_dedup_key: Some(DEDUP_ORPHAN_DOWNLOADS_AUDIT),
        default_interval_secs: Some(604_800),
        visibility: JobVisibility::System,
    },
    JobSpec {
        kind: "process_delayed_grabs",
        queue_class: QueueClass::ExternalApi,
        default_priority: 10,
        schedule_dedup_key: Some(DEDUP_PROCESS_DELAYED_GRABS),
        default_interval_secs: Some(60),
        visibility: JobVisibility::System,
    },
    JobSpec {
        kind: "rss_sync",
        queue_class: QueueClass::ExternalApi,
        default_priority: 5,
        schedule_dedup_key: Some(DEDUP_RSS_SYNC),
        default_interval_secs: Some(900),
        visibility: JobVisibility::Queue,
    },
    JobSpec {
        kind: "missing_upgrade_sweep",
        queue_class: QueueClass::ExternalApi,
        default_priority: 5,
        schedule_dedup_key: Some(DEDUP_MISSING_UPGRADE_SWEEP),
        default_interval_secs: Some(3600),
        visibility: JobVisibility::Queue,
    },
    JobSpec {
        kind: "profile_sync",
        queue_class: QueueClass::ExternalApi,
        default_priority: 0,
        schedule_dedup_key: Some(DEDUP_PROFILE_SYNC),
        default_interval_secs: Some(86_400),
        visibility: JobVisibility::System,
    },
    JobSpec {
        kind: "prowlarr_sync",
        queue_class: QueueClass::ExternalApi,
        default_priority: 0,
        schedule_dedup_key: Some(DEDUP_PROWLARR_SYNC),
        default_interval_secs: Some(86_400),
        visibility: JobVisibility::System,
    },
    // --- Scheduled catalog, library, and sidecar sync tasks ---
    JobSpec {
        kind: "anime_mapping_sync",
        queue_class: QueueClass::ExternalApi,
        default_priority: 0,
        schedule_dedup_key: Some(DEDUP_ANIME_MAPPING_SYNC),
        default_interval_secs: Some(86_400),
        visibility: JobVisibility::System,
    },
    JobSpec {
        kind: "imdb_ratings_sync",
        queue_class: QueueClass::ExternalApi,
        default_priority: 0,
        schedule_dedup_key: Some(DEDUP_IMDB_RATINGS_SYNC),
        default_interval_secs: Some(604_800),
        visibility: JobVisibility::Library,
    },
    JobSpec {
        kind: "metadata_refresh",
        queue_class: QueueClass::ExternalApi,
        default_priority: 0,
        schedule_dedup_key: Some(DEDUP_METADATA_REFRESH),
        default_interval_secs: Some(43_200),
        visibility: JobVisibility::Library,
    },
    JobSpec {
        kind: "artwork_sync",
        queue_class: QueueClass::ExternalApi,
        default_priority: 0,
        schedule_dedup_key: Some(DEDUP_ARTWORK_SYNC),
        default_interval_secs: Some(21_600),
        visibility: JobVisibility::System,
    },
    JobSpec {
        kind: "library_rescan",
        queue_class: QueueClass::DiskIo,
        default_priority: 0,
        schedule_dedup_key: Some(DEDUP_LIBRARY_SCAN_ALL),
        default_interval_secs: Some(86_400),
        visibility: JobVisibility::Library,
    },
    JobSpec {
        kind: "collection_sync",
        queue_class: QueueClass::ExternalApi,
        default_priority: 0,
        schedule_dedup_key: Some(DEDUP_COLLECTION_SYNC),
        default_interval_secs: Some(86_400),
        visibility: JobVisibility::Library,
    },
    JobSpec {
        kind: "plex_watchlist_sync",
        queue_class: QueueClass::ExternalApi,
        default_priority: 0,
        schedule_dedup_key: Some(DEDUP_PLEX_WATCHLIST_SYNC),
        default_interval_secs: Some(1800),
        visibility: JobVisibility::System,
    },
    JobSpec {
        kind: "watch_activity_sync",
        queue_class: QueueClass::ExternalApi,
        default_priority: 0,
        schedule_dedup_key: Some(DEDUP_WATCH_ACTIVITY_SYNC),
        default_interval_secs: Some(21_600),
        visibility: JobVisibility::System,
    },
    JobSpec {
        kind: "retention_evaluate",
        queue_class: QueueClass::DiskIo,
        default_priority: 0,
        schedule_dedup_key: Some(DEDUP_RETENTION_EVALUATE),
        default_interval_secs: Some(86_400),
        visibility: JobVisibility::System,
    },
    JobSpec {
        kind: "retention_execute",
        queue_class: QueueClass::DiskIo,
        default_priority: 0,
        schedule_dedup_key: Some(DEDUP_RETENTION_EXECUTE),
        default_interval_secs: Some(3_600),
        visibility: JobVisibility::System,
    },
    JobSpec {
        kind: "import_list_sync_all",
        queue_class: QueueClass::ExternalApi,
        default_priority: 0,
        schedule_dedup_key: Some(DEDUP_IMPORT_LIST_SYNC_ALL),
        default_interval_secs: Some(3600),
        visibility: JobVisibility::System,
    },
    JobSpec {
        kind: "mdblist_watchlist_sync",
        queue_class: QueueClass::ExternalApi,
        default_priority: 0,
        schedule_dedup_key: Some(DEDUP_MDBLIST_WATCHLIST_SYNC),
        default_interval_secs: Some(1800),
        visibility: JobVisibility::System,
    },
    JobSpec {
        kind: "trakt_watchlist_sync",
        queue_class: QueueClass::ExternalApi,
        default_priority: 0,
        schedule_dedup_key: Some(DEDUP_TRAKT_WATCHLIST_SYNC),
        default_interval_secs: Some(1800),
        visibility: JobVisibility::System,
    },
    JobSpec {
        kind: "subtitle_backlog_sweep",
        queue_class: QueueClass::ExternalApi,
        default_priority: -2,
        schedule_dedup_key: Some(DEDUP_SUBTITLE_BACKLOG_SWEEP),
        default_interval_secs: Some(7_200),
        visibility: JobVisibility::Library,
    },
    // --- On-demand jobs ---
    JobSpec {
        kind: "library_scan",
        queue_class: QueueClass::DiskIo,
        default_priority: 0,
        schedule_dedup_key: None,
        default_interval_secs: None,
        visibility: JobVisibility::Library,
    },
    JobSpec {
        kind: "library_scan_all",
        queue_class: QueueClass::DiskIo,
        default_priority: 0,
        schedule_dedup_key: Some(DEDUP_LIBRARY_SCAN_ALL),
        default_interval_secs: None,
        visibility: JobVisibility::Library,
    },
    JobSpec {
        kind: "organize_apply",
        queue_class: QueueClass::DiskIo,
        default_priority: 0,
        schedule_dedup_key: None,
        default_interval_secs: None,
        visibility: JobVisibility::Library,
    },
    JobSpec {
        kind: "organize_apply_bulk",
        queue_class: QueueClass::DiskIo,
        default_priority: 0,
        schedule_dedup_key: None,
        default_interval_secs: None,
        visibility: JobVisibility::Library,
    },
    JobSpec {
        kind: "routing_reconcile_apply",
        queue_class: QueueClass::DiskIo,
        default_priority: 0,
        schedule_dedup_key: None,
        default_interval_secs: None,
        visibility: JobVisibility::Library,
    },
    JobSpec {
        kind: "target_move",
        queue_class: QueueClass::DiskIo,
        default_priority: 0,
        schedule_dedup_key: None,
        default_interval_secs: None,
        visibility: JobVisibility::Library,
    },
    JobSpec {
        kind: "target_search",
        queue_class: QueueClass::ExternalApi,
        default_priority: 0,
        schedule_dedup_key: None,
        default_interval_secs: None,
        visibility: JobVisibility::Queue,
    },
    JobSpec {
        kind: "recompute_profile_cutoffs",
        queue_class: QueueClass::Fast,
        default_priority: 0,
        schedule_dedup_key: None,
        default_interval_secs: None,
        visibility: JobVisibility::System,
    },
    JobSpec {
        kind: "import_list_sync",
        queue_class: QueueClass::ExternalApi,
        default_priority: 0,
        schedule_dedup_key: None,
        default_interval_secs: None,
        visibility: JobVisibility::System,
    },
    JobSpec {
        kind: "subtitle_post_import",
        queue_class: QueueClass::ExternalApi,
        default_priority: 5,
        schedule_dedup_key: None,
        default_interval_secs: None,
        visibility: JobVisibility::Library,
    },
    JobSpec {
        kind: "subtitle_sync_timing",
        queue_class: QueueClass::DiskIo,
        default_priority: 5,
        schedule_dedup_key: None,
        default_interval_secs: None,
        visibility: JobVisibility::Library,
    },
    JobSpec {
        kind: "subtitle_inventory_backfill",
        queue_class: QueueClass::DiskIo,
        default_priority: -5,
        schedule_dedup_key: None,
        default_interval_secs: None,
        visibility: JobVisibility::System,
    },
    JobSpec {
        kind: "arr_migration",
        queue_class: QueueClass::ExternalApi,
        default_priority: 5,
        schedule_dedup_key: None,
        default_interval_secs: None,
        visibility: JobVisibility::System,
    },
];

/// Looks up the declarative [`JobSpec`] for a job kind.
pub fn find_job_spec(kind: &str) -> Option<&'static JobSpec> {
    ALL_JOB_SPECS.iter().find(|spec| spec.kind == kind)
}

/// Returns the RBAC visibility tier for a job kind (defaults to [`JobVisibility::System`] for
/// unknown kinds so unlisted jobs fail closed).
pub fn job_visibility(kind: &str) -> JobVisibility {
    if kind.starts_with("library.") {
        return JobVisibility::Library;
    }
    find_job_spec(kind)
        .map(|s| s.visibility)
        .unwrap_or(JobVisibility::System)
}

/// Returns `true` when a job kind is visible to callers holding `library.view`.
pub fn is_library_job_kind(kind: &str) -> bool {
    job_visibility(kind) == JobVisibility::Library
}

/// Returns `true` when a job kind is visible to Arr v3 callers holding `queue.view`.
pub fn is_queue_job_kind(kind: &str) -> bool {
    job_visibility(kind) == JobVisibility::Queue
}

/// Canonical `dedup_key` for scheduled tasks shared across the scheduler ticker, manual schedule
/// trigger endpoint, `/api/v1/*` routes, and Arr v3 commands so duplicate jobs cannot run concurrently.
pub fn canonical_schedule_dedup_key(task_key: &str) -> String {
    find_job_spec(task_key)
        .and_then(|s| s.schedule_dedup_key)
        .map(str::to_string)
        .unwrap_or_else(|| format!("schedule:{task_key}"))
}

/// Default scheduling priority for a scheduled task key.
pub fn schedule_priority(task_key: &str) -> i32 {
    find_job_spec(task_key)
        .map(|s| s.default_priority)
        .unwrap_or(0)
}

/// Default [`QueueClass`] for a scheduled task key.
pub fn schedule_queue_class(task_key: &str) -> QueueClass {
    find_job_spec(task_key)
        .map(|s| s.queue_class)
        .unwrap_or(QueueClass::Fast)
}

pub fn target_search_dedup_key(target_id: impl std::fmt::Display) -> String {
    format!("target_search:{target_id}")
}

/// Returns an episode- or season-scoped dedup key when searching a single episode/season
/// so parallel retries on different episodes of the same series do not deduplicate each other.
pub fn target_search_scoped_dedup_key(
    target_id: impl std::fmt::Display,
    season: Option<i32>,
    episode: Option<i32>,
) -> String {
    match (season, episode) {
        (Some(s), Some(e)) => format!("target_search:{target_id}:s{s}:e{e}"),
        (Some(s), None) => format!("target_search:{target_id}:s{s}"),
        _ => target_search_dedup_key(target_id),
    }
}

pub fn library_scan_dedup_key(library_id: impl std::fmt::Display) -> String {
    format!("scan:library:{library_id}")
}

pub fn target_move_dedup_key(target_id: impl std::fmt::Display) -> String {
    format!("target_move:{target_id}")
}

pub fn organize_apply_dedup_key(target_id: impl std::fmt::Display) -> String {
    format!("organize_apply:{target_id}")
}

fn sorted_target_ids_digest_hex(target_ids: &[marquee_domain::VersionTargetId]) -> String {
    use sha2::{Digest, Sha256};

    let mut ids: Vec<i64> = target_ids.iter().map(|id| id.as_i64()).collect();
    ids.sort_unstable();
    ids.dedup();
    let mut hasher = Sha256::new();
    for id in ids {
        hasher.update(id.to_le_bytes());
    }
    let digest = hex::encode(hasher.finalize());
    digest[..16].to_string()
}

/// Deterministic, sorted-ID SHA-256 deduplication key for bulk routing reconciliation jobs.
pub fn routing_reconcile_dedup_key(target_ids: &[marquee_domain::VersionTargetId]) -> String {
    format!(
        "routing_reconcile_apply:{}",
        sorted_target_ids_digest_hex(target_ids)
    )
}

/// Deterministic, sorted-ID SHA-256 deduplication key for explicit-target bulk organize jobs.
pub fn organize_apply_bulk_dedup_key(target_ids: &[marquee_domain::VersionTargetId]) -> String {
    format!(
        "organize_apply_bulk:targets:{}",
        sorted_target_ids_digest_hex(target_ids)
    )
}

/// Deterministic SHA-256 deduplication key covering the full bulk organize scope
/// `(library_id, sorted+deduped target_ids, sorted+deduped exclude_target_ids, normalized search)`.
pub fn organize_apply_bulk_scope_dedup_key(
    library_id: Option<marquee_domain::LibraryId>,
    target_ids: Option<&[marquee_domain::VersionTargetId]>,
    exclude_target_ids: &[marquee_domain::VersionTargetId],
    search: Option<&str>,
) -> String {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    match library_id {
        Some(lid) => {
            hasher.update(b"L:");
            hasher.update(lid.as_i64().to_le_bytes());
        }
        None => hasher.update(b"L:all"),
    }
    hasher.update(b"\0");
    match target_ids {
        Some(ids) => {
            hasher.update(b"T:");
            hasher.update(sorted_target_ids_digest_hex(ids).as_bytes());
        }
        None => hasher.update(b"T:all"),
    }
    hasher.update(b"\0");
    hasher.update(b"X:");
    hasher.update(sorted_target_ids_digest_hex(exclude_target_ids).as_bytes());
    hasher.update(b"\0");
    let norm_search = search
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .unwrap_or_default();
    hasher.update(b"S:");
    hasher.update(norm_search.as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!("organize_apply_bulk:{}", &digest[..24])
}

pub fn import_list_sync_dedup_key(list_id: impl std::fmt::Display) -> String {
    format!("import_list_sync:{list_id}")
}

/// Deterministic, length-bounded dedup key for path-scoped completed-download scans
/// (`DownloadedMoviesScan` / `DownloadedEpisodesScan` with an explicit `path`).
pub fn cdh_path_scan_dedup_key(
    scan_path: &str,
    scope_tag: &str,
    arr_command: &str,
    library_id: Option<i64>,
) -> String {
    use sha2::{Digest, Sha256};

    let mut collapsed = String::with_capacity(scan_path.len());
    let mut prev_slash = false;
    for ch in scan_path.trim().chars() {
        let c = if ch == '\\' { '/' } else { ch };
        if c == '/' {
            if !prev_slash {
                collapsed.push('/');
            }
            prev_slash = true;
        } else {
            collapsed.push(c);
            prev_slash = false;
        }
    }
    let trimmed = if collapsed.len() > 1 {
        collapsed.trim_end_matches('/')
    } else {
        collapsed.as_str()
    };
    let mut hasher = Sha256::new();
    hasher.update(arr_command.as_bytes());
    hasher.update(b"\0");
    hasher.update(scope_tag.as_bytes());
    hasher.update(b"\0");
    if let Some(lib_id) = library_id {
        hasher.update(lib_id.to_string().as_bytes());
    }
    hasher.update(b"\0");
    hasher.update(trimmed.as_bytes());
    let digest = hex::encode(hasher.finalize());
    format!("cdh:path:{}", &digest[..32])
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn all_job_specs_have_unique_kinds_and_valid_schedule_metadata() {
        let mut seen = BTreeSet::new();
        let mut scheduled_count = 0usize;
        for spec in ALL_JOB_SPECS {
            assert!(
                seen.insert(spec.kind),
                "duplicate JobSpec kind '{}'",
                spec.kind
            );
            if let Some(interval) = spec.default_interval_secs {
                scheduled_count += 1;
                assert!(interval >= 60, "schedule '{}' interval too short", spec.kind);
                assert!(
                    spec.schedule_dedup_key.is_some(),
                    "scheduled job '{}' must declare schedule_dedup_key",
                    spec.kind
                );
            }
        }
        assert_eq!(scheduled_count, 27);
        assert!(is_library_job_kind("library_scan"));
        assert!(is_library_job_kind("library.custom"));
        assert!(is_queue_job_kind("rss_sync"));
        assert_eq!(job_visibility("unknown_custom_job"), JobVisibility::System);
    }
}
