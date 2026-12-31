//! Lifecycle & Storage Retention sidecar (`retention/`).
//!
//! Owns [`RetentionService`], `watch_activity_sync`, rule CRUD, 5 fail-closed safety gates,
//! `ReadDb` dry-run preview simulation, Leaving Soon grace workflow, and execution jobs.
//! Does *not* own media server HTTP protocols (`marquee-integrations::media_servers`),
//! `user_identities` (`external_auth`), or sibling sidecar tables (`requests`, `watchlist`).
//! Invariants: strictly 1-way sidecar; never holds DB write transactions across external HTTP or
//! disk I/O; uses narrow read-only lookup traits (`WatchlistLookup`, `RequestProvenanceLookup`).

mod execute;
mod preview;
mod rules;
mod watch_sync;

use std::sync::Arc;

use marquee_db::DbPools;

use crate::config_store::ConfigStore;
use crate::events::EventBus;
use crate::external_auth::ExternalAuthService;
use crate::hooks::{RequestProvenanceLookup, WatchCompletionHook, WatchlistLookup};
use crate::jobs::JobEngine;
use crate::media_servers::MediaServerService;
use crate::tags::TagService;
use crate::targets::TargetService;

pub use execute::{
    JOB_RETENTION_EVALUATE, JOB_RETENTION_EXECUTE, KEEP_TAG_NAME, LeavingSoonItemView,
    RetentionEvalRunSummary, RetentionEvaluateJobHandler, RetentionExecRunSummary,
    RetentionExecuteJobHandler, RetentionTargetLifecycleHook,
};
pub use preview::{
    RetentionHistoryView, RetentionPreviewReport, SafetyGateStatus, WatchSyncCursorView,
};
pub use rules::{RetentionRuleView, SaveRetentionRuleInput};
pub use watch_sync::{JOB_WATCH_ACTIVITY_SYNC, WatchActivitySyncJobHandler, WatchSyncSummary};

#[derive(Clone)]
pub struct RetentionService {
    pub(super) db: DbPools,
    pub(super) media_servers: MediaServerService,
    pub(super) external_auth: ExternalAuthService,
    pub(super) config_store: ConfigStore,
    #[allow(dead_code)]
    pub(super) events: EventBus,
    pub(super) watchlist_lookup: Option<Arc<dyn WatchlistLookup>>,
    pub(super) request_provenance: Option<Arc<dyn RequestProvenanceLookup>>,
    pub(super) watch_completion_hook: Option<Arc<dyn WatchCompletionHook>>,
    pub(super) targets: Option<TargetService>,
    pub(super) tags: Option<TagService>,
    pub(super) jobs: Option<JobEngine>,
}

impl RetentionService {
    pub fn new(
        db: DbPools,
        media_servers: MediaServerService,
        external_auth: ExternalAuthService,
        config_store: ConfigStore,
        events: EventBus,
    ) -> Self {
        Self {
            db,
            media_servers,
            external_auth,
            config_store,
            events,
            watchlist_lookup: None,
            request_provenance: None,
            watch_completion_hook: None,
            targets: None,
            tags: None,
            jobs: None,
        }
    }

    pub fn with_watchlist_lookup(mut self, lookup: Arc<dyn WatchlistLookup>) -> Self {
        self.watchlist_lookup = Some(lookup);
        self
    }

    pub fn with_request_provenance(mut self, lookup: Arc<dyn RequestProvenanceLookup>) -> Self {
        self.request_provenance = Some(lookup);
        self
    }

    pub fn with_watch_completion_hook(mut self, hook: Arc<dyn WatchCompletionHook>) -> Self {
        self.watch_completion_hook = Some(hook);
        self
    }

    pub fn with_targets(mut self, targets: TargetService) -> Self {
        self.targets = Some(targets);
        self
    }

    pub fn with_tags(mut self, tags: TagService) -> Self {
        self.tags = Some(tags);
        self
    }

    pub fn with_jobs(mut self, jobs: JobEngine) -> Self {
        self.jobs = Some(jobs);
        self
    }
}
