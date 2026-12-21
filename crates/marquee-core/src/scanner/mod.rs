//! Disk library scanner service (`ScannerService`), job constants, and probe-failure sentinels.
//!
//! Owns `ScannerService` wiring (bounded `ffprobe` `MediaInfoProber`, shared `TargetLockRegistry`,
//! `TargetLifecycleHook`s) and submodule re-exports (`library_scan`, `target_scan`, `discovery`,
//! `scan_indexing`, `tmdb_match`, `jobs`, `types`). Does *not* own download imports (`importer`).
//! Invariants: shares per-target locks with `TargetService` so scans and relocations never race;
//! never imports sidecars directly.

mod discovery;
mod jobs;
mod library_scan;
mod scan_indexing;
mod target_scan;
mod tmdb_match;
mod types;

pub use jobs::LibraryScanJobHandler;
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
pub(super) const SCAN_DB_BATCH_CHUNK: usize = 250;

pub(super) fn is_probe_failed_sentinel(raw: Option<&str>) -> bool {
    raw.is_some_and(|s| s.trim() == PROBE_FAILED_SENTINEL || s.contains("\"probe_failed\":true"))
}

use crate::hooks::TargetLifecycleHook;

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
}
