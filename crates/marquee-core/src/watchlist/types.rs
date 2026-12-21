//! DTOs, inputs, and Plex sync summary types for the `watchlist` sidecar.
//!
//! Owns `AddWatchlistItemInput`, `WatchlistItemView`, `PlexWatchlistSyncUserResult`, and
//! `PlexWatchlistSyncBatchResult`. Does *not* own MDBList sync types (`watchlist::mdblist_sync`)
//! or watchlist settings (`watchlist::settings`).
//! Invariants: pure serializable DTOs representing merged multi-source (`local`/`plex`/`mdblist`) views.

use chrono::{DateTime, Utc};
use marquee_domain::{
    MediaItemId, MediaRequestId, MediaType, QualityProfileId, RequestStatus, UserId,
    WatchlistSource,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize)]
pub struct AddWatchlistItemInput {
    pub media_type: MediaType,
    pub tmdb_id: i32,
    #[serde(default)]
    pub tvdb_id: Option<i32>,
    #[serde(default)]
    pub imdb_id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub year: Option<i32>,
    #[serde(default)]
    pub poster_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchlistItemView {
    pub media_type: MediaType,
    pub tmdb_id: i32,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub sources: Vec<WatchlistSource>,
    pub added_at: DateTime<Utc>,
    pub in_library: bool,
    pub media_item_id: Option<MediaItemId>,
    pub available_profile_ids: Vec<QualityProfileId>,
    pub request_status: Option<RequestStatus>,
    pub request_id: Option<MediaRequestId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlexWatchlistSyncUserResult {
    pub user_id: UserId,
    pub synced_items: usize,
    pub pruned_items: u64,
    pub skipped_unmatched: usize,
    pub auto_requested: usize,
    pub token_stale: bool,
    #[serde(default)]
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped_reason: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PlexWatchlistSyncBatchResult {
    pub users_processed: usize,
    pub users_succeeded: usize,
    pub users_token_stale: usize,
    pub users_failed: usize,
    pub total_synced_items: usize,
    pub total_pruned_items: u64,
    pub total_auto_requested: usize,
    pub skipped_disabled: bool,
}
