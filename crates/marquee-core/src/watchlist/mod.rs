//! Personal watchlist sidecar (local bookmarks, Plex Discover & MDBList sync, identity cleanup hook).
//!
//! Owns `WatchlistService` and `WatchlistIdentityLifecycleHook` (registered on Core `IamService`
//! and `ExternalAuthService` so Core never mutates `user_watchlist_items` directly).

mod jobs;
mod mdblist_sync;
mod plex_sync;
mod service;
mod types;

use std::sync::Arc;

use async_trait::async_trait;
use sea_orm::{ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter};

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

use marquee_db::{DbPools, entities::user_watchlist_items};
use marquee_domain::{UserId, WatchlistSource};
use marquee_integrations::http::HttpClientFactory;
use marquee_integrations::resilience::HttpResilience;

use crate::crypto::SecretKey;
use crate::error::CoreError;
use crate::events::{DomainEvent, EventBus};
use crate::hooks::IdentityLifecycleHook;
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
        self.plex_discover_base_url = Some(base_url.into().trim_end_matches('/').to_string());
        self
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
