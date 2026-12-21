//! Personal watchlist sidecar (local bookmarks, Plex Discover, MDBList & Trakt sync, identity cleanup hook).
//!
//! Owns `WatchlistService`, `user_watchlist_items`, `user_watchlist_links` (non-login MDBList
//! and Trakt credentials), `user_watchlist_preferences`, `watchlist.settings`, and
//! `WatchlistIdentityLifecycleHook` (registered on Core `IamService` and `ExternalAuthService`).
//! Does *not* query Core auth/RBAC/identity tables directly — delegates token access, active-user
//! filtering, and schedule updates to Core services.

mod auto_request;
mod jobs;
mod mdblist_sync;
mod plex_sync;
mod service;
pub(crate) mod settings;
mod trakt_sync;
mod types;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use moka::future::Cache;
use sea_orm::{ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter};

pub use jobs::PlexWatchlistSyncJobHandler;
pub use mdblist_sync::{
    JOB_MDBLIST_WATCHLIST_SYNC, MdbListAccountLinkStatus, MdbListWatchlistSyncBatchResult,
    MdbListWatchlistSyncJobHandler, MdbListWatchlistSyncUserResult,
};
pub use settings::{
    CONFIG_KEY_WATCHLIST_SETTINGS, UpdateWatchlistSettingsInput, WatchlistSettings,
};
pub use trakt_sync::{
    JOB_TRAKT_WATCHLIST_SYNC, TraktAccountLinkStatus, TraktDeviceLinkPollOutcome,
    TraktDeviceLinkStart, TraktWatchlistSyncBatchResult, TraktWatchlistSyncJobHandler,
    TraktWatchlistSyncUserResult,
};
pub use types::{
    AddWatchlistItemInput, PlexWatchlistSyncBatchResult, PlexWatchlistSyncUserResult,
    WatchlistItemView,
};

pub const JOB_PLEX_WATCHLIST_SYNC: &str = "plex_watchlist_sync";

use marquee_db::{DbPools, entities::user_watchlist_items};
use marquee_domain::{UserId, WatchlistSource};
use marquee_integrations::http::HttpClientFactory;
use marquee_integrations::resilience::HttpResilience;

use crate::auth::AuthService;
use crate::config_store::ConfigStore;
use crate::crypto::SecretKey;
use crate::error::CoreError;
use crate::events::{DomainEvent, EventBus};
use crate::external_auth::ExternalAuthService;
use crate::hooks::IdentityLifecycleHook;
use crate::requests::RequestService;
use crate::settings::SettingsService;

#[derive(Clone)]
pub struct WatchlistService {
    pub(super) db: DbPools,
    pub(super) secret_key: Arc<SecretKey>,
    pub(super) config_store: Option<ConfigStore>,
    pub(super) external_auth: Option<ExternalAuthService>,
    pub(super) settings: SettingsService,
    pub(super) requests: RequestService,
    pub(super) http: HttpClientFactory,
    pub(super) http_resilience: HttpResilience,
    pub(super) events: EventBus,
    pub(super) plex_discover_base_url: Option<String>,
    pub(super) plex_max_pages: Option<usize>,
    trakt_pending_codes: Cache<String, trakt_sync::PendingTraktDeviceLink>,
    trakt_refresh_locks: Cache<i64, Arc<tokio::sync::Mutex<()>>>,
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
        let trakt_pending_codes = Cache::builder()
            .max_capacity(256)
            .time_to_live(Duration::from_secs(900))
            .build();
        let trakt_refresh_locks = Cache::builder()
            .max_capacity(256)
            .time_to_idle(Duration::from_secs(600))
            .build();
        Self {
            db,
            secret_key,
            config_store: None,
            external_auth: None,
            settings,
            requests,
            http,
            http_resilience,
            events,
            plex_discover_base_url: None,
            plex_max_pages: None,
            trakt_pending_codes,
            trakt_refresh_locks,
        }
    }

    pub fn with_config_store(mut self, config_store: ConfigStore) -> Self {
        self.config_store = Some(config_store);
        self
    }

    pub fn with_external_auth(mut self, external_auth: ExternalAuthService) -> Self {
        self.external_auth = Some(external_auth);
        self
    }

    /// Override the Plex Discover API base URL (intended for tests with wiremock).
    pub fn with_plex_discover_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.plex_discover_base_url = Some(base_url.into().trim_end_matches('/').to_string());
        self
    }

    /// Override the maximum Plex Discover pagination depth (intended for truncation safety tests).
    pub fn with_plex_max_pages(mut self, max_pages: usize) -> Self {
        self.plex_max_pages = Some(max_pages.max(1));
        self
    }

    pub(super) fn config_store(&self) -> ConfigStore {
        self.config_store
            .clone()
            .unwrap_or_else(|| ConfigStore::new(self.db.clone(), self.secret_key.clone()))
    }

    pub(super) fn external_auth_service(&self) -> ExternalAuthService {
        self.external_auth.clone().unwrap_or_else(|| {
            ExternalAuthService::new(
                self.db.clone(),
                self.secret_key.clone(),
                AuthService::new(self.db.clone()),
                self.settings.clone(),
                self.http.clone(),
            )
            .with_config_store(self.config_store())
        })
    }
}

/// Sidecar [`IdentityLifecycleHook`] that prunes provider-synced watchlist rows inside the caller's
/// transaction whenever a user's Plex identity is unlinked, revoked, or reassigned.
pub struct WatchlistIdentityLifecycleHook {
    events: EventBus,
}

impl WatchlistIdentityLifecycleHook {
    pub fn new(events: EventBus) -> Self {
        Self { events }
    }
}

#[async_trait]
impl IdentityLifecycleHook for WatchlistIdentityLifecycleHook {
    async fn on_identity_unlinked_tx(
        &self,
        tx: &DatabaseTransaction,
        user_id: UserId,
        provider: &str,
    ) -> Result<(), CoreError> {
        if provider == "plex" {
            user_watchlist_items::Entity::delete_many()
                .filter(user_watchlist_items::Column::UserId.eq(user_id.to_string()))
                .filter(
                    user_watchlist_items::Column::Source.eq(WatchlistSource::Plex.as_str()),
                )
                .exec(tx)
                .await?;
        }
        Ok(())
    }

    async fn on_identity_reassigned_tx(
        &self,
        tx: &DatabaseTransaction,
        from_user_id: UserId,
        _to_user_id: UserId,
        provider: &str,
    ) -> Result<(), CoreError> {
        if provider == "plex" {
            user_watchlist_items::Entity::delete_many()
                .filter(user_watchlist_items::Column::UserId.eq(from_user_id.to_string()))
                .filter(
                    user_watchlist_items::Column::Source.eq(WatchlistSource::Plex.as_str()),
                )
                .exec(tx)
                .await?;
        }
        Ok(())
    }

    async fn last_synced_at_conn(
        &self,
        conn: &sea_orm::DatabaseConnection,
        user_id: UserId,
        provider: &str,
    ) -> Result<Option<chrono::DateTime<chrono::Utc>>, CoreError> {
        if provider != "plex" {
            return Ok(None);
        }
        use sea_orm::QueryOrder;
        let row = user_watchlist_items::Entity::find()
            .filter(user_watchlist_items::Column::UserId.eq(user_id.to_string()))
            .filter(user_watchlist_items::Column::Source.eq(WatchlistSource::Plex.as_str()))
            .filter(user_watchlist_items::Column::SyncedAt.is_not_null())
            .order_by_desc(user_watchlist_items::Column::SyncedAt)
            .one(conn)
            .await?;
        Ok(row.and_then(|r| r.synced_at.map(|dt| dt.with_timezone(&chrono::Utc))))
    }

    async fn after_identity_changed(&self, affected_users: &[UserId], provider: &str) {
        if provider == "plex" {
            for &user_id in affected_users {
                self.events
                    .publish(DomainEvent::WatchlistUpdated { user_id });
            }
        }
    }
}
