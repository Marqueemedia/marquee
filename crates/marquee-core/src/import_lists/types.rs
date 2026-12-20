use chrono::{DateTime, Utc};
use marquee_domain::{
    ImportExclusionId, ImportListAction, ImportListId, ImportListMediaFilter,
    ImportListProviderType, LibraryId, MediaType, QualityProfileId, RootFolderId, TagId, UserId,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize)]
pub struct ImportListView {
    pub id: ImportListId,
    pub name: String,
    pub provider: ImportListProviderType,
    pub enabled: bool,
    pub action: ImportListAction,
    pub media_filter: ImportListMediaFilter,
    pub config: Value,
    pub has_secret_override: bool,
    pub show_on_discover: bool,
    pub discover_sort_order: i32,
    pub target_library_id: Option<LibraryId>,
    pub quality_profile_id: Option<QualityProfileId>,
    pub root_folder_id: Option<RootFolderId>,
    pub monitored: bool,
    pub search_on_add: bool,
    pub min_rating: Option<f64>,
    pub min_year: Option<i32>,
    pub max_items_per_sync: i32,
    pub sync_interval_minutes: i32,
    pub request_user_id: Option<UserId>,
    pub tag_ids: Vec<TagId>,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub last_sync_status: Option<String>,
    pub last_sync_error: Option<String>,
    pub last_item_count: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateImportListInput {
    pub name: String,
    pub provider: ImportListProviderType,
    pub enabled: bool,
    pub action: ImportListAction,
    pub media_filter: ImportListMediaFilter,
    pub config: Value,
    pub secret_override: Option<String>,
    pub show_on_discover: bool,
    pub discover_sort_order: i32,
    pub target_library_id: Option<LibraryId>,
    pub quality_profile_id: Option<QualityProfileId>,
    pub root_folder_id: Option<RootFolderId>,
    pub monitored: bool,
    pub search_on_add: bool,
    pub min_rating: Option<f64>,
    pub min_year: Option<i32>,
    pub max_items_per_sync: i32,
    pub sync_interval_minutes: i32,
    pub request_user_id: Option<UserId>,
    pub tag_ids: Vec<TagId>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpdateImportListInput {
    pub name: String,
    pub enabled: bool,
    pub action: ImportListAction,
    pub media_filter: ImportListMediaFilter,
    pub config: Value,
    /// `None` preserves existing secret; `Some("")` clears it.
    pub secret_override: Option<String>,
    pub show_on_discover: bool,
    pub discover_sort_order: i32,
    pub target_library_id: Option<LibraryId>,
    pub quality_profile_id: Option<QualityProfileId>,
    pub root_folder_id: Option<RootFolderId>,
    pub monitored: bool,
    pub search_on_add: bool,
    pub min_rating: Option<f64>,
    pub min_year: Option<i32>,
    pub max_items_per_sync: i32,
    pub sync_interval_minutes: i32,
    pub request_user_id: Option<UserId>,
    pub tag_ids: Vec<TagId>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportListTestOutcome {
    pub ok: bool,
    pub sample_titles: Vec<String>,
    pub fetched_count: usize,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ImportListSyncOutcome {
    pub import_list_id: i64,
    pub fetched: usize,
    pub cached_items: usize,
    pub added_to_library: usize,
    pub requests_created: usize,
    pub skipped_existing: usize,
    pub skipped_excluded: usize,
    pub skipped_filtered: usize,
    pub errors: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportExclusionView {
    pub id: ImportExclusionId,
    pub media_type: MediaType,
    pub tmdb_id: i32,
    pub title: String,
    pub year: Option<i32>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateImportExclusionInput {
    pub media_type: MediaType,
    pub tmdb_id: i32,
    pub title: String,
    pub year: Option<i32>,
}
