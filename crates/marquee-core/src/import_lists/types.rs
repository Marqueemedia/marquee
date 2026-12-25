//! Data transfer types for import list views, mutations, provider tests, and sync reports.
//!
//! Owns `ImportListView`, `CreateImportListInput`, `UpdateImportListInput`,
//! `ImportListTestOutcome`, and `ImportListSyncOutcome`. Does *not* own DB persistence
//! (`import_lists::service`) or sync execution (`import_lists::sync`).
//! Invariant: custom `Debug` impls redact `secret_override` so secrets never leak to logs.

use std::str::FromStr;

use chrono::{DateTime, Utc};
use marquee_db::entities::import_lists;
use marquee_domain::{
    ImportListAction, ImportListId, ImportListMediaFilter, ImportListProviderType,
    ImportListSyncLevel, LibraryId, QualityProfileId, RootFolderId, TagId, UserId,
};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::CoreError;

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
    pub owner_user_id: Option<UserId>,
    pub shared_with_users: bool,
    pub sync_level: ImportListSyncLevel,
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
    pub secret_override: Option<SecretString>,
    #[serde(default)]
    pub trakt_oauth_grant_id: Option<String>,
    #[serde(default)]
    pub oauth_grant_id: Option<String>,
    pub show_on_discover: bool,
    pub discover_sort_order: i32,
    #[serde(default)]
    pub shared_with_users: bool,
    #[serde(default)]
    pub sync_level: ImportListSyncLevel,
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
    /// `None` preserves existing secret (unless `clear_secret` is `Some(true)`); `Some("")` clears it.
    pub secret_override: Option<SecretString>,
    /// When `Some(true)`, explicitly clears any stored `secret_enc` on this import list.
    #[serde(default)]
    pub clear_secret: Option<bool>,
    #[serde(default)]
    pub trakt_oauth_grant_id: Option<String>,
    #[serde(default)]
    pub oauth_grant_id: Option<String>,
    pub show_on_discover: bool,
    pub discover_sort_order: i32,
    #[serde(default)]
    pub shared_with_users: bool,
    #[serde(default)]
    pub sync_level: ImportListSyncLevel,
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
            .field("clear_secret", &self.clear_secret)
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
    pub unmonitored: usize,
    pub removed: usize,
    pub sync_level_logged: usize,
    pub errors: usize,
}

#[derive(Clone, Deserialize)]
pub struct CreatePersonalImportListInput {
    pub name: String,
    pub provider: ImportListProviderType,
    pub enabled: bool,
    pub action: ImportListAction,
    pub media_filter: ImportListMediaFilter,
    pub config: Value,
    pub secret_override: Option<SecretString>,
    #[serde(default)]
    pub oauth_grant_id: Option<String>,
    pub show_on_discover: bool,
    pub discover_sort_order: i32,
    pub min_rating: Option<f64>,
    pub min_year: Option<i32>,
    pub max_items_per_sync: i32,
    pub sync_interval_minutes: i32,
}

impl std::fmt::Debug for CreatePersonalImportListInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatePersonalImportListInput")
            .field("name", &self.name)
            .field("provider", &self.provider)
            .field("enabled", &self.enabled)
            .field("action", &self.action)
            .field("media_filter", &self.media_filter)
            .field(
                "secret_override",
                &self.secret_override.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

#[derive(Clone, Deserialize)]
pub struct UpdatePersonalImportListInput {
    pub name: String,
    pub enabled: bool,
    pub action: ImportListAction,
    pub media_filter: ImportListMediaFilter,
    pub config: Value,
    pub secret_override: Option<SecretString>,
    #[serde(default)]
    pub clear_secret: Option<bool>,
    #[serde(default)]
    pub oauth_grant_id: Option<String>,
    pub show_on_discover: bool,
    pub discover_sort_order: i32,
    pub min_rating: Option<f64>,
    pub min_year: Option<i32>,
    pub max_items_per_sync: i32,
    pub sync_interval_minutes: i32,
}

impl std::fmt::Debug for UpdatePersonalImportListInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdatePersonalImportListInput")
            .field("name", &self.name)
            .field("enabled", &self.enabled)
            .field("action", &self.action)
            .field("media_filter", &self.media_filter)
            .field(
                "secret_override",
                &self.secret_override.as_ref().map(|_| "[REDACTED]"),
            )
            .field("clear_secret", &self.clear_secret)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SharedImportListPreferenceView {
    pub id: ImportListId,
    pub name: String,
    pub provider: ImportListProviderType,
    pub item_count: i32,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub hidden: bool,
    pub shared_with_users: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct AccountListsOverview {
    pub personal_lists_enabled: bool,
    pub max_personal_lists: i32,
    pub lists: Vec<ImportListView>,
    pub shared_lists: Vec<SharedImportListPreferenceView>,
}

/// Ownership filter enforced when reading, updating, testing, browsing, or re-authorizing
/// a saved `import_lists` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ListOwnerScope {
    GlobalOnly,
    OwnedBy(UserId),
}

impl ListOwnerScope {
    pub(super) fn matches(self, owner_user_id: Option<&str>) -> bool {
        match self {
            Self::GlobalOnly => owner_user_id.is_none(),
            Self::OwnedBy(uid) => owner_user_id == Some(uid.to_string().as_str()),
        }
    }
}

pub(super) fn model_to_view(
    row: import_lists::Model,
    tag_ids: Vec<TagId>,
) -> Result<ImportListView, CoreError> {
    let provider = ImportListProviderType::from_str(&row.provider)
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("Invalid provider in DB: {e}")))?;
    let action = ImportListAction::from_str(&row.action)
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("Invalid action in DB: {e}")))?;
    let media_filter = ImportListMediaFilter::from_str(&row.media_filter)
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("Invalid media_filter in DB: {e}")))?;
    let sync_level = ImportListSyncLevel::from_str(&row.sync_level).unwrap_or_default();
    let config = serde_json::from_str(&row.config_json).unwrap_or(Value::Object(Default::default()));
    let request_user_id = row
        .request_user_id
        .as_deref()
        .and_then(|s| UserId::from_str(s).ok());
    let owner_user_id = row
        .owner_user_id
        .as_deref()
        .and_then(|s| UserId::from_str(s).ok());
    Ok(ImportListView {
        id: ImportListId::new(row.id),
        name: row.name,
        provider,
        enabled: row.enabled,
        action,
        media_filter,
        config,
        has_secret_override: row
            .secret_enc
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty()),
        show_on_discover: row.show_on_discover,
        discover_sort_order: row.discover_sort_order,
        owner_user_id,
        shared_with_users: row.shared_with_users,
        sync_level,
        target_library_id: row.target_library_id.map(LibraryId::new),
        quality_profile_id: row.quality_profile_id.map(QualityProfileId::new),
        root_folder_id: row.root_folder_id.map(RootFolderId::new),
        monitored: row.monitored,
        search_on_add: row.search_on_add,
        min_rating: row.min_rating,
        min_year: row.min_year,
        max_items_per_sync: row.max_items_per_sync,
        sync_interval_minutes: row.sync_interval_minutes,
        request_user_id,
        tag_ids,
        last_synced_at: row.last_synced_at.map(|t| t.with_timezone(&Utc)),
        last_sync_status: row.last_sync_status,
        last_sync_error: row.last_sync_error,
        last_item_count: row.last_item_count,
        created_at: row.created_at.with_timezone(&Utc),
        updated_at: row.updated_at.with_timezone(&Utc),
    })
}
