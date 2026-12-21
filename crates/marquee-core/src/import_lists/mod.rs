//! Import lists sidecar module: automated discovery list syncing into catalog or requests.
//!
//! Owns `ImportListService`, sync job constants, and public re-exports from `service`, `sync`,
//! `jobs`, and `types`. Does *not* own core auth/RBAC tables (`iam/`) or `import_exclusions` (`targets/`).
//! Invariant: operates as a strictly one-way sidecar delegating to Core services (`CatalogService`, `TargetService`, `RoutingService`).

mod jobs;
mod service;
mod sync;
mod types;

use std::sync::Arc;

use marquee_db::DbPools;
use marquee_integrations::http::HttpClientFactory;
use marquee_integrations::resilience::HttpResilience;

use crate::catalog::CatalogService;
use crate::crypto::SecretKey;
use crate::events::EventBus;
use crate::jobs::JobEngine;
use crate::requests::RequestService;
use crate::routing::RoutingService;
use crate::settings::SettingsService;
use crate::targets::TargetService;

pub use jobs::ImportListSyncJobHandler;
pub use types::{
    CreateImportListInput, ImportListSyncOutcome, ImportListTestOutcome, ImportListView,
    UpdateImportListInput,
};

pub const JOB_IMPORT_LIST_SYNC: &str = "import_list_sync";
pub const JOB_IMPORT_LIST_SYNC_ALL: &str = "import_list_sync_all";

#[derive(Clone)]
pub struct ImportListService {
    pub(super) db: DbPools,
    pub(super) secret_key: Arc<SecretKey>,
    pub(super) settings: SettingsService,
    pub(super) catalog: CatalogService,
    pub(super) targets: TargetService,
    pub(super) routing: RoutingService,
    pub(super) requests: RequestService,
    pub(super) jobs: JobEngine,
    #[allow(dead_code)]
    pub(super) http: HttpClientFactory,
    #[allow(dead_code)]
    pub(super) http_resilience: HttpResilience,
    pub(super) events: EventBus,
}

impl ImportListService {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        db: DbPools,
        secret_key: Arc<SecretKey>,
        settings: SettingsService,
        catalog: CatalogService,
        targets: TargetService,
        routing: RoutingService,
        requests: RequestService,
        jobs: JobEngine,
        http: HttpClientFactory,
        http_resilience: HttpResilience,
        events: EventBus,
    ) -> Self {
        Self {
            db,
            secret_key,
            settings,
            catalog,
            targets,
            routing,
            requests,
            jobs,
            http,
            http_resilience,
            events,
        }
    }
}
