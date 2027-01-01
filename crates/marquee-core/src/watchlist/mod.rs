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
mod trakt;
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
pub use trakt::{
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
    trakt_pending_codes: Cache<String, trakt::PendingTraktDeviceLink>,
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

#[async_trait]
impl crate::hooks::WatchlistLookup for WatchlistService {
    async fn watchlisted_media_item_ids(
        &self,
        media_item_ids: &[marquee_domain::MediaItemId],
    ) -> Result<std::collections::HashSet<marquee_domain::MediaItemId>, CoreError> {
        self.watchlisted_users_by_media_item_ids(media_item_ids)
            .await
            .map(|m| m.into_keys().collect())
    }

    async fn watchlisted_users_by_media_item_ids(
        &self,
        media_item_ids: &[marquee_domain::MediaItemId],
    ) -> Result<
        std::collections::HashMap<marquee_domain::MediaItemId, Vec<marquee_domain::UserId>>,
        CoreError,
    > {
        use marquee_db::entities::media_external_ids;
        use std::collections::{HashMap, HashSet};

        if media_item_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let conn = self.db.read().conn();
        let mut by_tmdb: HashMap<(bool, i32), Vec<marquee_domain::MediaItemId>> = HashMap::new();
        let mut by_tvdb: HashMap<i32, Vec<marquee_domain::MediaItemId>> = HashMap::new();
        let mut by_imdb: HashMap<String, Vec<marquee_domain::MediaItemId>> = HashMap::new();

        for chunk in media_item_ids.chunks(400) {
            let ids: Vec<i64> = chunk.iter().map(|id| id.as_i64()).collect();
            let ext_rows = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::MediaItemId.is_in(ids))
                .all(conn)
                .await?;
            for r in ext_rows {
                let mid = marquee_domain::MediaItemId::new(r.media_item_id);
                match r.provider.as_str() {
                    "tmdb_movie" => {
                        if let Ok(n) = r.external_id.parse::<i32>() {
                            by_tmdb.entry((true, n)).or_default().push(mid);
                        }
                    }
                    "tmdb_tv" => {
                        if let Ok(n) = r.external_id.parse::<i32>() {
                            by_tmdb.entry((false, n)).or_default().push(mid);
                        }
                    }
                    "tvdb" => {
                        if let Ok(n) = r.external_id.parse::<i32>() {
                            by_tvdb.entry(n).or_default().push(mid);
                        }
                    }
                    "imdb" => {
                        by_imdb.entry(r.external_id).or_default().push(mid);
                    }
                    _ => {}
                }
            }
        }
        if by_tmdb.is_empty() && by_tvdb.is_empty() && by_imdb.is_empty() {
            return Ok(HashMap::new());
        }

        let wl_rows = user_watchlist_items::Entity::find().all(conn).await?;
        let mut out: HashMap<marquee_domain::MediaItemId, HashSet<marquee_domain::UserId>> =
            HashMap::new();
        for w in wl_rows {
            let Ok(uid) = w.user_id.parse::<marquee_domain::UserId>() else {
                continue;
            };
            let is_movie = w.media_type == "movie";
            if let Some(mids) = by_tmdb.get(&(is_movie, w.tmdb_id)) {
                for &mid in mids {
                    out.entry(mid).or_default().insert(uid);
                }
            }
            if let Some(vid) = w.tvdb_id
                && let Some(mids) = by_tvdb.get(&vid)
            {
                for &mid in mids {
                    out.entry(mid).or_default().insert(uid);
                }
            }
            if let Some(ref iid) = w.imdb_id
                && let Some(mids) = by_imdb.get(iid)
            {
                for &mid in mids {
                    out.entry(mid).or_default().insert(uid);
                }
            }
        }
        Ok(out
            .into_iter()
            .map(|(mid, set)| {
                let mut v: Vec<_> = set.into_iter().collect();
                v.sort_unstable();
                (mid, v)
            })
            .collect())
    }
}
