use chrono::{DateTime, Utc};
use marquee_domain::{
    MediaItemId, MediaRequestId, MediaType, QualityProfileId, RequestStatus, WatchlistSource,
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
