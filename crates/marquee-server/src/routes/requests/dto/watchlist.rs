//! OpenAPI wire DTOs for `/api/v1/watchlist/*` personal bookmarks.
//!
//! Owns `WatchlistItemResponse` and `AddWatchlistItemBody`.
//! Does *not* own account linking DTOs (`account_links`) or HTTP handlers (`super::watchlist`).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use marquee_core::WatchlistItemView;
use marquee_domain::{
    MediaItemId, MediaRequestId, MediaType, QualityProfileId, RequestStatus, WatchlistSource,
};

#[derive(Debug, Serialize, ToSchema)]
pub struct WatchlistItemResponse {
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

impl From<WatchlistItemView> for WatchlistItemResponse {
    fn from(v: WatchlistItemView) -> Self {
        Self {
            media_type: v.media_type,
            tmdb_id: v.tmdb_id,
            tvdb_id: v.tvdb_id,
            imdb_id: v.imdb_id,
            title: v.title,
            year: v.year,
            poster_url: v.poster_url,
            sources: v.sources,
            added_at: v.added_at,
            in_library: v.in_library,
            media_item_id: v.media_item_id,
            available_profile_ids: v.available_profile_ids,
            request_status: v.request_status,
            request_id: v.request_id,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AddWatchlistItemBody {
    pub media_type: MediaType,
    pub tmdb_id: i32,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub title: Option<String>,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
}
