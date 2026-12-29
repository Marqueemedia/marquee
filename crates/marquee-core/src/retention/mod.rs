//! Lifecycle & Storage Retention sidecar (`retention/`).
//!
//! Owns [`RetentionService`], `watch_activity_sync`, rule CRUD, 5 fail-closed safety gates, and
//! `ReadDb` dry-run preview simulation.
//! Does *not* own media server HTTP protocols (`marquee-integrations::media_servers`),
//! `user_identities` (`external_auth`), or sibling sidecar tables (`requests`, `watchlist`).
//! Invariants: strictly 1-way sidecar; never holds DB write transactions across external HTTP or
//! disk I/O; uses narrow read-only lookup traits (`WatchlistLookup`, `RequestProvenanceLookup`).

mod preview;
mod rules;
mod watch_sync;

use std::sync::Arc;

use marquee_db::DbPools;

use crate::config_store::ConfigStore;
use crate::events::EventBus;
use crate::external_auth::ExternalAuthService;
use crate::hooks::{RequestProvenanceLookup, WatchlistLookup};
use crate::media_servers::MediaServerService;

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
}
