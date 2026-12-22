//! Per-user Trakt OAuth Device Flow linking (`user_watchlist_links`) and watchlist sync + auto-request job handler.
//!
//! Owns Device Code start/poll, encrypted `TraktOAuthToken` storage and 24-hour refresh/rotation
//! in sidecar-owned `user_watchlist_links` (never Core `user_identities`), `/sync/last_activities`
//! short-circuiting, TMDB poster enrichment (never hotlinking Trakt CDN), and delegation to the
//! unified `watchlist::auto_request` engine.
//! Does *not* own Plex (`plex_sync`), MDBList (`mdblist_sync`), or admin Import Lists (`import_lists`).
//! Invariants: all Trakt/TMDB HTTP calls run outside DB write transactions; duplicate Trakt links
//! across users return `409 Conflict`; disabled users are skipped via Core `IamService`.

use chrono::DateTime;
use chrono::Utc;
use marquee_domain::UserId;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};

pub const JOB_TRAKT_WATCHLIST_SYNC: &str = "trakt_watchlist_sync";
pub(super) const PROVIDER_TRAKT: &str = "trakt";
pub(super) const TRAKT_WATCHLIST_PAGE_SIZE: u32 = 100;
pub(super) const TRAKT_WATCHLIST_MAX_ITEMS: usize = 1_000;
pub(super) const TRAKT_WATCHLIST_MAX_PAGES: u32 = 10;
pub(super) const TRAKT_TOKEN_REFRESH_LEEWAY_SECS: i64 = 3_600;
pub(super) const MAX_POSTER_LOOKUPS_PER_SYNC: usize = 25;
pub(super) const MAX_IMDB_LOOKUPS_PER_SYNC: usize = 25;

pub(super) fn trakt_link_token_aad(user_id: UserId) -> String {
    format!("user_watchlist_links:{user_id}:{PROVIDER_TRAKT}:oauth_token")
}

#[derive(Clone)]
pub(super) struct PendingTraktDeviceLink {
    pub user_id: UserId,
    pub device_code: SecretString,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraktAccountLinkStatus {
    pub linked: bool,
    pub username: Option<String>,
    pub token_stale: bool,
    pub auto_request_enabled: bool,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub app_configured: bool,
    pub oauth_configured: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraktDeviceLinkStart {
    pub poll_id: String,
    pub user_code: String,
    pub verification_url: String,
    pub expires_in: u64,
    pub interval: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraktDeviceLinkPollOutcome {
    /// `"pending"`, `"slow_down"`, `"linked"`, `"expired"`, or `"denied"`.
    pub status: String,
    pub link: Option<TraktAccountLinkStatus>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct TraktWatchlistSyncUserResult {
    pub user_id: String,
    pub fetched: usize,
    pub upserted: usize,
    pub removed: usize,
    pub requests_created: usize,
    pub token_stale: bool,
    pub skipped_unchanged: bool,
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct TraktWatchlistSyncBatchResult {
    pub users_processed: usize,
    pub users_failed: usize,
    pub total_upserted: usize,
    pub total_requests_created: usize,
    pub results: Vec<TraktWatchlistSyncUserResult>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct TraktLinkMetadata {
    #[serde(default)]
    pub(super) watchlist_watermark: Option<String>,
}


mod link;
mod sync;

pub use self::sync::TraktWatchlistSyncJobHandler;
