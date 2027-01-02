//! Disk library scanner service (`ScannerService`), job constants, and probe-failure sentinels.
//!
//! Owns `ScannerService` wiring (bounded `ffprobe` `MediaInfoProber`, shared `TargetLockRegistry`,
//! `TargetLifecycleHook`s) and submodule re-exports (`library_scan`, `target_scan`, `discovery`,
//! `fs_guard`, `label_picker`, `metadata_upsert`, `persistence`, `scan_indexing`, `tmdb_match`,
//! `jobs`, `types`). Does *not* own download imports (`importer`).
//! Invariants: shares per-target locks with `TargetService` so scans and relocations never race;
//! never imports sidecars directly.

mod discovery;
mod fs_guard;
mod jobs;
mod label_picker;
mod library_scan;
mod metadata_upsert;
mod path_rescan;
mod persistence;
mod scan_indexing;
mod stem_swap;
mod target_scan;
mod target_scan_commit;
mod tmdb_match;
mod types;

pub use jobs::LibraryScanJobHandler;
pub use path_rescan::ResolvedPathRescanTargets;
pub use types::{LibraryScanReport, ScanOptions, TargetScanReport, UnmatchedFile};

use std::sync::Arc;

use marquee_db::DbPools;
use marquee_integrations::mediainfo::MediaInfoProber;
use tokio::sync::Semaphore;

use crate::catalog::CatalogService;
use crate::config_store::ConfigStore;
use crate::events::EventBus;
use crate::quality::QualityService;
use crate::settings::SettingsService;
use crate::targets::{TargetLockRegistry, TargetService};

pub const JOB_LIBRARY_SCAN: &str = "library_scan";
pub const JOB_LIBRARY_RESCAN: &str = "library_rescan";
pub const JOB_LIBRARY_SCAN_ALL: &str = "library_scan_all";

pub(super) const MAX_SCAN_DEPTH: usize = 8;
pub(super) const MAX_UNMATCHED_FILES: usize = 10_000;
pub(super) const PROBE_FAILED_SENTINEL: &str = r#"{"probe_failed":true}"#;
pub(super) const PROBE_FAILED_RETRY_SECS: i64 = 86_400;
pub(super) const SCAN_DB_BATCH_CHUNK: usize = 250;

pub(super) fn is_probe_failed_sentinel(raw: Option<&str>) -> bool {
    raw.is_some_and(|s| s.trim() == PROBE_FAILED_SENTINEL || s.contains("\"probe_failed\":true"))
}

pub(super) fn make_probe_failed_sentinel(now_unix: i64) -> String {
    format!(r#"{{"probe_failed":true,"failed_at":{now_unix}}}"#)
}

pub(super) fn should_retry_probe_failed(raw: Option<&str>, now_unix: i64) -> bool {
    if !is_probe_failed_sentinel(raw) {
        return false;
    }
    let Some(text) = raw else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(text) else {
        return false;
    };
    val.get("failed_at")
        .and_then(serde_json::Value::as_i64)
        .is_some_and(|failed_at| now_unix.saturating_sub(failed_at) >= PROBE_FAILED_RETRY_SECS)
}

use crate::hooks::{FileLifecycleHook, TargetLifecycleHook};

#[derive(Clone)]
pub struct ScannerService {
    pub(super) db: DbPools,
    pub(super) config_store: ConfigStore,
    pub(super) quality: QualityService,
    pub(super) catalog: CatalogService,
    pub(super) targets: TargetService,
    pub(super) settings: SettingsService,
    pub(super) events: EventBus,
    pub(super) prober: MediaInfoProber,
    pub(super) target_locks: Arc<TargetLockRegistry>,
    pub(super) target_hooks: Vec<Arc<dyn TargetLifecycleHook>>,
    pub(super) file_hooks: Vec<Arc<dyn FileLifecycleHook>>,
}

impl ScannerService {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        db: DbPools,
        config_store: ConfigStore,
        quality: QualityService,
        catalog: CatalogService,
        targets: TargetService,
        settings: SettingsService,
        events: EventBus,
        ffprobe_semaphore: Arc<Semaphore>,
    ) -> Self {
        let target_locks = targets.target_locks();
        Self {
            db,
            config_store,
            quality,
            catalog,
            targets,
            settings,
            events,
            prober: MediaInfoProber::with_semaphore(ffprobe_semaphore),
            target_locks,
            target_hooks: Vec::new(),
            file_hooks: Vec::new(),
        }
    }

    pub fn with_target_locks(mut self, target_locks: Arc<TargetLockRegistry>) -> Self {
        self.target_locks = target_locks;
        self
    }

    pub fn with_target_hook(mut self, hook: Arc<dyn TargetLifecycleHook>) -> Self {
        self.target_hooks.push(hook);
        self
    }

    pub fn with_file_hook(mut self, hook: Arc<dyn FileLifecycleHook>) -> Self {
        self.file_hooks.push(hook);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PROBE_FAILED_RETRY_SECS, PROBE_FAILED_SENTINEL, is_probe_failed_sentinel,
        make_probe_failed_sentinel, should_retry_probe_failed,
    };

    #[test]
    fn probe_failed_sentinel_retries_only_after_cooldown() {
        let t0 = 1_700_000_000i64;
        let sentinel = make_probe_failed_sentinel(t0);
        assert!(is_probe_failed_sentinel(Some(&sentinel)));
        assert!(!should_retry_probe_failed(Some(&sentinel), t0 + 60));
        assert!(should_retry_probe_failed(
            Some(&sentinel),
            t0 + PROBE_FAILED_RETRY_SECS
        ));
        assert!(!should_retry_probe_failed(
            Some(PROBE_FAILED_SENTINEL),
            t0 + PROBE_FAILED_RETRY_SECS * 10
        ));
        assert!(!should_retry_probe_failed(Some(r#"{"streams":[]}"#), t0));
    }
}
