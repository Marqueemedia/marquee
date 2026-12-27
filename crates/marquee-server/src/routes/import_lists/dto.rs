//! Request and response DTOs for global Import List HTTP routes (`/import-lists/*`).
//!
//! Owns `utoipa`-annotated DTO structs, `From` conversions from `marquee-core` views, and
//! redacted `Debug` implementations shared between `routes::import_lists` and `routes::account_lists`.
//! Does *not* own HTTP handlers (`import_lists::mod`, `import_lists::oauth`) or business logic.

use std::fmt;

use chrono::{DateTime, Utc};
use marquee_core::{
    ImportListOAuthPoll, ImportListOAuthProviders, ImportListOAuthStart, ImportListTestOutcome,
    ImportListView, MultiUserImportListStatus, MultiUserSharingMode,
};
use marquee_domain::{
    ImportListAction, ImportListId, ImportListMediaFilter, ImportListProviderType,
    ImportListSyncLevel, LibraryId, QualityProfileId, RootFolderId, TagId, UserId,
};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

#[derive(Debug, Serialize, ToSchema)]
pub struct ImportListResponse {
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

impl From<ImportListView> for ImportListResponse {
    fn from(v: ImportListView) -> Self {
        Self {
            id: v.id,
            name: v.name,
            provider: v.provider,
            enabled: v.enabled,
            action: v.action,
            media_filter: v.media_filter,
            config: v.config,
            has_secret_override: v.has_secret_override,
            show_on_discover: v.show_on_discover,
            discover_sort_order: v.discover_sort_order,
            owner_user_id: v.owner_user_id,
            shared_with_users: v.shared_with_users,
            sync_level: v.sync_level,
            target_library_id: v.target_library_id,
            quality_profile_id: v.quality_profile_id,
            root_folder_id: v.root_folder_id,
            monitored: v.monitored,
            search_on_add: v.search_on_add,
            min_rating: v.min_rating,
            min_year: v.min_year,
            max_items_per_sync: v.max_items_per_sync,
            sync_interval_minutes: v.sync_interval_minutes,
            request_user_id: v.request_user_id,
            tag_ids: v.tag_ids,
            last_synced_at: v.last_synced_at,
            last_sync_status: v.last_sync_status,
            last_sync_error: v.last_sync_error,
            last_item_count: v.last_item_count,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

pub(crate) fn default_true() -> bool {
    true
}
pub(crate) fn default_sort_order() -> i32 {
    100
}
pub(crate) fn default_max_items() -> i32 {
    50
}
pub(crate) fn default_sync_interval() -> i32 {
    720
}

#[derive(Deserialize, ToSchema)]
pub struct CreateImportListBody {
    pub name: String,
    pub provider: ImportListProviderType,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub action: ImportListAction,
    #[serde(default)]
    pub media_filter: ImportListMediaFilter,
    pub config: Value,
    #[schema(value_type = Option<String>)]
    pub secret_override: Option<SecretString>,
    #[serde(default)]
    pub trakt_oauth_grant_id: Option<String>,
    #[serde(default)]
    pub oauth_grant_id: Option<String>,
    #[serde(default)]
    pub show_on_discover: bool,
    #[serde(default = "default_sort_order")]
    pub discover_sort_order: i32,
    #[serde(default)]
    pub shared_with_users: bool,
    #[serde(default)]
    pub sync_level: ImportListSyncLevel,
    pub target_library_id: Option<LibraryId>,
    pub quality_profile_id: Option<QualityProfileId>,
    pub root_folder_id: Option<RootFolderId>,
    #[serde(default = "default_true")]
    pub monitored: bool,
    #[serde(default)]
    pub search_on_add: bool,
    pub min_rating: Option<f64>,
    pub min_year: Option<i32>,
    #[serde(default = "default_max_items")]
    pub max_items_per_sync: i32,
    #[serde(default = "default_sync_interval")]
    pub sync_interval_minutes: i32,
    pub request_user_id: Option<UserId>,
    #[serde(default)]
    pub tag_ids: Vec<TagId>,
}

impl fmt::Debug for CreateImportListBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateImportListBody")
            .field("name", &self.name)
            .field("provider", &self.provider)
            .field(
                "secret_override",
                &self.secret_override.as_ref().map(|_| "[REDACTED]"),
            )
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize, ToSchema)]
pub struct UpdateImportListBody {
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub action: ImportListAction,
    #[serde(default)]
    pub media_filter: ImportListMediaFilter,
    pub config: Value,
    #[schema(value_type = Option<String>)]
    pub secret_override: Option<SecretString>,
    #[serde(default)]
    pub clear_secret: Option<bool>,
    #[serde(default)]
    pub trakt_oauth_grant_id: Option<String>,
    #[serde(default)]
    pub oauth_grant_id: Option<String>,
    #[serde(default)]
    pub show_on_discover: bool,
    #[serde(default = "default_sort_order")]
    pub discover_sort_order: i32,
    #[serde(default)]
    pub shared_with_users: bool,
    #[serde(default)]
    pub sync_level: ImportListSyncLevel,
    pub target_library_id: Option<LibraryId>,
    pub quality_profile_id: Option<QualityProfileId>,
    pub root_folder_id: Option<RootFolderId>,
    #[serde(default = "default_true")]
    pub monitored: bool,
    #[serde(default)]
    pub search_on_add: bool,
    pub min_rating: Option<f64>,
    pub min_year: Option<i32>,
    #[serde(default = "default_max_items")]
    pub max_items_per_sync: i32,
    #[serde(default = "default_sync_interval")]
    pub sync_interval_minutes: i32,
    pub request_user_id: Option<UserId>,
    #[serde(default)]
    pub tag_ids: Vec<TagId>,
}

impl fmt::Debug for UpdateImportListBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpdateImportListBody")
            .field("name", &self.name)
            .field(
                "secret_override",
                &self.secret_override.as_ref().map(|_| "[REDACTED]"),
            )
            .field("clear_secret", &self.clear_secret)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize, ToSchema)]
pub struct TestImportListBody {
    pub provider: ImportListProviderType,
    pub config: Value,
    #[schema(value_type = Option<String>)]
    pub secret_override: Option<SecretString>,
    #[serde(default)]
    pub clear_secret: Option<bool>,
    #[serde(default)]
    pub trakt_oauth_grant_id: Option<String>,
    #[serde(default)]
    pub oauth_grant_id: Option<String>,
    pub saved_list_id: Option<ImportListId>,
}

impl fmt::Debug for TestImportListBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestImportListBody")
            .field("provider", &self.provider)
            .field(
                "secret_override",
                &self.secret_override.as_ref().map(|_| "[REDACTED]"),
            )
            .field("clear_secret", &self.clear_secret)
            .field("saved_list_id", &self.saved_list_id)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ImportListTestResponse {
    pub ok: bool,
    pub sample_titles: Vec<String>,
    pub fetched_count: usize,
}

impl From<ImportListTestOutcome> for ImportListTestResponse {
    fn from(v: ImportListTestOutcome) -> Self {
        Self {
            ok: v.ok,
            sample_titles: v.sample_titles,
            fetched_count: v.fetched_count,
        }
    }
}

#[derive(Default, Deserialize, ToSchema)]
pub struct BrowseMdbListBody {
    /// `"user"` (your own lists) or `"top"` (popular public lists).
    pub scope: Option<String>,
    pub grant_id: Option<String>,
    pub saved_list_id: Option<ImportListId>,
    #[schema(value_type = Option<String>)]
    pub secret_override: Option<SecretString>,
}

impl fmt::Debug for BrowseMdbListBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BrowseMdbListBody")
            .field("scope", &self.scope)
            .field("grant_id", &self.grant_id.as_ref().map(|_| "[REDACTED]"))
            .field("saved_list_id", &self.saved_list_id)
            .field(
                "secret_override",
                &self.secret_override.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

#[derive(Default, Deserialize, ToSchema)]
pub struct BrowseTraktListsBody {
    /// `"user"` (OAuth personal lists), `"trending"`, or `"popular"`.
    pub scope: Option<String>,
    pub grant_id: Option<String>,
    pub saved_list_id: Option<ImportListId>,
}

impl fmt::Debug for BrowseTraktListsBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BrowseTraktListsBody")
            .field("scope", &self.scope)
            .field("grant_id", &self.grant_id.as_ref().map(|_| "[REDACTED]"))
            .field("saved_list_id", &self.saved_list_id)
            .finish()
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ImportListOAuthProvidersResponse {
    pub plex: bool,
    pub trakt: bool,
    pub tmdb: bool,
    pub simkl: bool,
    pub anilist: bool,
    pub myanimelist: bool,
    pub mdblist: bool,
}

impl From<ImportListOAuthProviders> for ImportListOAuthProvidersResponse {
    fn from(v: ImportListOAuthProviders) -> Self {
        Self {
            plex: v.plex,
            trakt: v.trakt,
            tmdb: v.tmdb,
            simkl: v.simkl,
            anilist: v.anilist,
            myanimelist: v.myanimelist,
            mdblist: v.mdblist,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct ImportListOAuthStartResponse {
    pub poll_id: String,
    pub flow_type: String,
    pub authorize_url: Option<String>,
    pub verification_url: Option<String>,
    pub user_code: Option<String>,
    pub expires_in: u64,
    pub interval: u64,
}

impl fmt::Debug for ImportListOAuthStartResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImportListOAuthStartResponse")
            .field("poll_id", &"[REDACTED]")
            .field("flow_type", &self.flow_type)
            .field(
                "authorize_url",
                &self.authorize_url.as_ref().map(|_| "[REDACTED]"),
            )
            .field("verification_url", &self.verification_url)
            .field("user_code", &self.user_code.as_ref().map(|_| "[REDACTED]"))
            .field("expires_in", &self.expires_in)
            .field("interval", &self.interval)
            .finish()
    }
}

impl From<ImportListOAuthStart> for ImportListOAuthStartResponse {
    fn from(v: ImportListOAuthStart) -> Self {
        Self {
            poll_id: v.poll_id,
            flow_type: v.flow_type,
            authorize_url: v.authorize_url,
            verification_url: v.verification_url,
            user_code: v.user_code,
            expires_in: v.expires_in,
            interval: v.interval,
        }
    }
}

#[derive(Deserialize, ToSchema)]
pub struct ImportListOAuthPollBody {
    pub poll_id: String,
    pub saved_list_id: Option<ImportListId>,
}

impl fmt::Debug for ImportListOAuthPollBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImportListOAuthPollBody")
            .field("poll_id", &"[REDACTED]")
            .field("saved_list_id", &self.saved_list_id)
            .finish()
    }
}

#[derive(Serialize, ToSchema)]
pub struct ImportListOAuthPollResponse {
    pub status: String,
    pub grant_id: Option<String>,
    pub account_id: Option<String>,
    pub username: Option<String>,
}

impl fmt::Debug for ImportListOAuthPollResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImportListOAuthPollResponse")
            .field("status", &self.status)
            .field("grant_id", &self.grant_id.as_ref().map(|_| "[REDACTED]"))
            .field("account_id", &self.account_id)
            .field("username", &self.username)
            .finish()
    }
}

impl From<ImportListOAuthPoll> for ImportListOAuthPollResponse {
    fn from(v: ImportListOAuthPoll) -> Self {
        Self {
            status: v.status,
            grant_id: v.grant_id,
            account_id: v.account_id,
            username: v.username,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MultiUserImportListStatusResponse {
    pub show_banner: bool,
    pub total_active_users: u64,
    pub non_admin_active_users: u64,
    pub max_personal_lists_per_user: i32,
}

impl From<MultiUserImportListStatus> for MultiUserImportListStatusResponse {
    fn from(v: MultiUserImportListStatus) -> Self {
        Self {
            show_banner: v.show_banner,
            total_active_users: v.total_active_users,
            non_admin_active_users: v.non_admin_active_users,
            max_personal_lists_per_user: v.max_personal_lists_per_user,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MultiUserSharingModeDto {
    ShareAll,
    AdminOnly,
    PerList,
    Dismiss,
}

impl From<MultiUserSharingModeDto> for MultiUserSharingMode {
    fn from(v: MultiUserSharingModeDto) -> Self {
        match v {
            MultiUserSharingModeDto::ShareAll => Self::ShareAll,
            MultiUserSharingModeDto::AdminOnly => Self::AdminOnly,
            MultiUserSharingModeDto::PerList => Self::PerList,
            MultiUserSharingModeDto::Dismiss => Self::Dismiss,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct MultiUserSharingBody {
    pub mode: MultiUserSharingModeDto,
}
