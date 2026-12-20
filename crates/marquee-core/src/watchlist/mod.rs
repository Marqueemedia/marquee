mod jobs;
mod mdblist_sync;
mod plex_sync;
mod service;
mod types;

use std::sync::Arc;

pub use jobs::PlexWatchlistSyncJobHandler;
pub use mdblist_sync::{
    JOB_MDBLIST_WATCHLIST_SYNC, MdbListAccountLinkStatus, MdbListWatchlistSyncBatchResult,
    MdbListWatchlistSyncJobHandler, MdbListWatchlistSyncUserResult,
};
pub use types::{
    AddWatchlistItemInput, PlexWatchlistSyncBatchResult, PlexWatchlistSyncUserResult,
    WatchlistItemView,
};

pub const JOB_PLEX_WATCHLIST_SYNC: &str = "plex_watchlist_sync";

use marquee_db::DbPools;
use marquee_integrations::http::HttpClientFactory;
use marquee_integrations::resilience::HttpResilience;

use crate::crypto::SecretKey;
use crate::events::EventBus;
use crate::requests::RequestService;
use crate::settings::SettingsService;

#[derive(Clone)]
pub struct WatchlistService {
    pub(super) db: DbPools,
    pub(super) secret_key: Arc<SecretKey>,
    pub(super) settings: SettingsService,
    pub(super) requests: RequestService,
    pub(super) http: HttpClientFactory,
    pub(super) http_resilience: HttpResilience,
    pub(super) events: EventBus,
    pub(super) plex_discover_base_url: Option<String>,
}

impl WatchlistService {
    pub fn new(
        db: DbPools,
        secret_key: Arc<SecretKey>,
        settings: SettingsService,
        requests: RequestService,
        http: HttpClientFactory,
        http_resilience: HttpResilience,
        events: EventBus,
    ) -> Self {
        Self {
            db,
            secret_key,
            settings,
            requests,
            http,
            http_resilience,
            events,
            plex_discover_base_url: None,
        }
    }

    /// Override the Plex Discover API base URL (intended for tests with wiremock).
    pub fn with_plex_discover_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.plex_discover_base_url = Some(base_url.into().trim().trim_end_matches('/').to_string());
        self
    }
}
