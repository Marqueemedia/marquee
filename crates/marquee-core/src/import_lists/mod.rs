//! Import lists sidecar module: automated discovery list syncing into catalog or requests.
//!
//! Owns `ImportListService`, sync job constants, and public re-exports from `service`, `sync`,
//! `jobs`, and `types`. Does *not* own core auth/RBAC tables (`iam/`) or `import_exclusions` (`targets/`).
//! Invariant: operates as a strictly one-way sidecar delegating to Core services (`CatalogService`, `TargetService`, `RoutingService`).

mod jobs;
mod oauth;
mod personal;
mod provider_factory;
mod reconcile;
mod resolve;
mod service;
mod settings;
mod sync;
mod trakt_oauth;
mod types;
mod validation;

use std::sync::Arc;
use std::time::Duration;

use marquee_db::DbPools;
use marquee_integrations::http::HttpClientFactory;
use marquee_integrations::resilience::HttpResilience;
use moka::future::Cache;

use crate::catalog::CatalogService;
use crate::crypto::SecretKey;
use crate::events::EventBus;
use crate::jobs::JobEngine;
use crate::requests::RequestService;
use crate::routing::RoutingService;
use crate::settings::SettingsService;
use crate::targets::TargetService;

pub use jobs::ImportListSyncJobHandler;
pub use oauth::{ImportListOAuthPoll, ImportListOAuthProviders, ImportListOAuthStart};
pub use settings::{
    CONFIG_KEY_IMPORT_LISTS_SETTINGS, DEFAULT_MAX_PERSONAL_LISTS_PER_USER, ImportListsSettings,
    MAX_MAX_PERSONAL_LISTS_PER_USER, MIN_MAX_PERSONAL_LISTS_PER_USER, MultiUserImportListStatus,
    MultiUserSharingMode,
};
pub use trakt_oauth::{ImportListTraktOAuthPoll, ImportListTraktOAuthStart};
pub use types::{
    AccountListsOverview, CreateImportListInput, CreatePersonalImportListInput,
    ImportListSyncOutcome, ImportListTestOutcome, ImportListView, SharedImportListPreferenceView,
    UpdateImportListInput, UpdatePersonalImportListInput,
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
    pub(super) http: HttpClientFactory,
    pub(super) http_resilience: HttpResilience,
    pub(super) events: EventBus,
    pub(super) plex_discover_base_url: Option<String>,
    trakt_pending_codes: Cache<String, trakt_oauth::PendingImportListTraktCode>,
    trakt_oauth_grants: Cache<String, trakt_oauth::AuthorizedImportListTraktGrant>,
    trakt_refresh_locks: Cache<i64, Arc<tokio::sync::Mutex<()>>>,
    provider_oauth_pending: Cache<String, oauth::PendingProviderOAuth>,
    provider_oauth_grants: Cache<String, oauth::AuthorizedProviderOAuthGrant>,
    oauth_providers_cache: Cache<String, marquee_integrations::lists::RelayOAuthProviders>,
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
        let trakt_pending_codes = Cache::builder()
            .max_capacity(256)
            .time_to_live(Duration::from_secs(900))
            .build();
        let trakt_oauth_grants = Cache::builder()
            .max_capacity(256)
            .time_to_live(Duration::from_secs(900))
            .build();
        let trakt_refresh_locks = Cache::builder()
            .max_capacity(256)
            .time_to_idle(Duration::from_secs(600))
            .build();
        let provider_oauth_pending = Cache::builder()
            .max_capacity(256)
            .time_to_live(Duration::from_secs(900))
            .build();
        let provider_oauth_grants = Cache::builder()
            .max_capacity(256)
            .time_to_live(Duration::from_secs(900))
            .build();
        let oauth_providers_cache = Cache::builder()
            .max_capacity(8)
            .time_to_live(Duration::from_secs(300))
            .build();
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
            plex_discover_base_url: None,
            trakt_pending_codes,
            trakt_oauth_grants,
            trakt_refresh_locks,
            provider_oauth_pending,
            provider_oauth_grants,
            oauth_providers_cache,
        }
    }

    /// Overrides the Plex Discover API base URL for `plex` token-mode lists (intended for tests).
    pub fn with_plex_discover_base_url(mut self, base_url: Option<String>) -> Self {
        self.plex_discover_base_url = base_url
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty());
        self
    }
}
