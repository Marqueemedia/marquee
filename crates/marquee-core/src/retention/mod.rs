//! Lifecycle & Storage Retention sidecar (`retention/`).
//!
//! Owns [`RetentionService`] and `watch_activity_sync` (Wave R1). Future waves add the
//! rule evaluator, 5 safety gates, Leaving Soon grace workflow, and `DowngradeToSibling`.
//! Does *not* own media server HTTP protocols (`marquee-integrations::media_servers`),
//! `user_identities` (`external_auth`), or sibling sidecar tables (`requests`, `watchlist`).
//! Invariants: strictly 1-way sidecar; never holds DB write transactions across external HTTP.

mod watch_sync;

use marquee_db::DbPools;

use crate::config_store::ConfigStore;
use crate::events::EventBus;
use crate::external_auth::ExternalAuthService;
use crate::media_servers::MediaServerService;

pub use watch_sync::{JOB_WATCH_ACTIVITY_SYNC, WatchActivitySyncJobHandler, WatchSyncSummary};

#[derive(Clone)]
pub struct RetentionService {
    pub(super) db: DbPools,
    pub(super) media_servers: MediaServerService,
    pub(super) external_auth: ExternalAuthService,
    #[allow(dead_code)]
    pub(super) config_store: ConfigStore,
    #[allow(dead_code)]
    pub(super) events: EventBus,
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
        }
    }
}
