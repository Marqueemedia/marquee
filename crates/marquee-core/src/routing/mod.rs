//! Library routing engine service (`RoutingService`), version placement settings, and reconcile jobs.
//!
//! Owns `RoutingService`, `CONFIG_KEY_VERSIONS_SETTINGS`, `JOB_ROUTING_RECONCILE_APPLY`, and
//! submodule re-exports (`rules`, `evaluate`, `jobs`, `types`). Does *not* own pure rule matching
//! (`marquee_domain::routing`) or on-disk target moves (`targets::relocation`).
//! Invariants: evaluation and reconcile previews are strictly `ReadDb`; actual moves delegate to
//! `TargetService::move_target` via async `DiskIo` jobs.

use marquee_db::DbPools;

use crate::config_store::ConfigStore;
use crate::quality::QualityService;

mod evaluate;
mod jobs;
mod rules;
mod types;
mod validation;

pub const CONFIG_KEY_VERSIONS_SETTINGS: &str = "versions.settings";
pub const JOB_ROUTING_RECONCILE_APPLY: &str = "routing_reconcile_apply";

pub(super) const ROUTING_BATCH_CHUNK_SIZE: usize = 500;

pub use jobs::RoutingReconcileApplyJobHandler;
pub(crate) use rules::disable_emptied_routing_rules_tx;
pub use types::{
    CreateRoutingRuleInput, EvaluateRoutingInput, EvaluateRoutingOutput, ReconcileApplyItem,
    ReconcileApplyReport, ReconcileItemError, ReconcileItemPreview, ReconcilePreviewFilter,
    RoutingRuleView, RoutingSuggestion, UpdateRoutingRuleInput, VersionsSettings,
};

#[derive(Clone)]
pub struct RoutingService {
    pub(super) db: DbPools,
    pub(super) config_store: ConfigStore,
    pub(super) quality: QualityService,
}

impl RoutingService {
    pub fn new(db: DbPools, config_store: ConfigStore, quality: QualityService) -> Self {
        Self {
            db,
            config_store,
            quality,
        }
    }
}
