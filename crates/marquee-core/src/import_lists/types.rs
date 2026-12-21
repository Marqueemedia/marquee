//! Data transfer types for import list views, mutations, provider tests, and sync reports.
//!
//! Owns `ImportListView`, `CreateImportListInput`, `UpdateImportListInput`,
//! `ImportListTestOutcome`, and `ImportListSyncOutcome`. Does *not* own DB persistence
//! (`import_lists::service`) or sync execution (`import_lists::sync`).
//! Invariant: custom `Debug` impls redact `secret_override` so secrets never leak to logs.

use chrono::{DateTime, Utc};
use marquee_domain::{
    ImportListAction, ImportListId, ImportListMediaFilter, ImportListProviderType, LibraryId,
    QualityProfileId, RootFolderId, TagId, UserId,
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

#[derive(Clone, Deserialize)]
pub struct CreateImportListInput {
    pub name: String,
    pub provider: ImportListProviderType,
    pub enabled: bool,
    pub action: ImportListAction,
    pub media_filter: ImportListMediaFilter,
    pub config: Value,
    pub secret_override: Option<String>,
    #[serde(default)]
    pub trakt_oauth_grant_id: Option<String>,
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

impl std::fmt::Debug for CreateImportListInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateImportListInput")
            .field("name", &self.name)
            .field("provider", &self.provider)
            .field("enabled", &self.enabled)
            .field("action", &self.action)
            .field("media_filter", &self.media_filter)
            .field("secret_override", &self.secret_override.as_ref().map(|_| "[REDACTED]"))
            .field("request_user_id", &self.request_user_id)
            .finish()
    }
}

#[derive(Clone, Deserialize)]
pub struct UpdateImportListInput {
    pub name: String,
    pub enabled: bool,
    pub action: ImportListAction,
    pub media_filter: ImportListMediaFilter,
    pub config: Value,
    /// `None` preserves existing secret; `Some("")` clears it.
    pub secret_override: Option<String>,
    #[serde(default)]
    pub trakt_oauth_grant_id: Option<String>,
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

impl std::fmt::Debug for UpdateImportListInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateImportListInput")
            .field("name", &self.name)
            .field("enabled", &self.enabled)
            .field("action", &self.action)
            .field("media_filter", &self.media_filter)
            .field("secret_override", &self.secret_override.as_ref().map(|_| "[REDACTED]"))
            .field("request_user_id", &self.request_user_id)
            .finish()
    }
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
