//! External import list HTTP routes (`/import-lists/*`).
//!
//! Owns DTO mapping, provider testing, MDBList/Trakt browsing, unified provider OAuth start/poll
//! endpoints, and manual/bulk sync triggers while delegating all list persistence and sync
//! orchestration to `marquee-core::import_lists`.
//! Invariants: all endpoints require `system.settings`; provider OAuth discovery/start/poll
//! require interactive `SessionUser`; MDBList and Trakt browsing use `POST` (may carry secret
//! overrides or rotate expiring OAuth refresh tokens); CRUD and saved-list OAuth re-authorization
//! record audit events.

use std::fmt;
use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::jobs::{DEDUP_IMPORT_LIST_SYNC_ALL, import_list_sync_dedup_key};
use marquee_core::{
    CreateImportListInput, EnqueueJobRequest, ImportListOAuthPoll, ImportListOAuthProviders,
    ImportListOAuthStart, ImportListTestOutcome, ImportListView, JOB_IMPORT_LIST_SYNC,
    JOB_IMPORT_LIST_SYNC_ALL, MultiUserImportListStatus, MultiUserSharingMode,
    UpdateImportListInput,
};
use marquee_domain::{
    ImportListAction, ImportListId, ImportListMediaFilter, ImportListProviderType, LibraryId,
    QualityProfileId, QueueClass, RootFolderId, TagId, UserId,
};
use marquee_integrations::{MdbListSummary, TraktListSummary};

use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{AuthUser, ServerState, SessionUser};
use crate::middleware::{RequireSystemSettings, SessionSystemSettings};
use crate::proxy::RequestContext;
use crate::routes::jobs::AsyncJobAcceptedResponse;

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

fn default_true() -> bool {
    true
}
fn default_sort_order() -> i32 {
    100
}
fn default_max_items() -> i32 {
    50
}
fn default_sync_interval() -> i32 {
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
            .field("grant_id", &self.grant_id)
            .field("saved_list_id", &self.saved_list_id)
            .field(
                "secret_override",
                &self.secret_override.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct BrowseTraktListsBody {
    /// `"user"` (OAuth personal lists), `"trending"`, or `"popular"`.
    pub scope: Option<String>,
    pub grant_id: Option<String>,
    pub saved_list_id: Option<ImportListId>,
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

#[derive(Debug, Serialize, ToSchema)]
pub struct ImportListOAuthStartResponse {
    pub poll_id: String,
    pub flow_type: String,
    pub authorize_url: Option<String>,
    pub verification_url: Option<String>,
    pub user_code: Option<String>,
    pub expires_in: u64,
    pub interval: u64,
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

#[derive(Debug, Deserialize, ToSchema)]
pub struct ImportListOAuthPollBody {
    pub poll_id: String,
    pub saved_list_id: Option<ImportListId>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ImportListOAuthPollResponse {
    pub status: String,
    pub grant_id: Option<String>,
    pub account_id: Option<String>,
    pub username: Option<String>,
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

#[utoipa::path(
    get,
    path = "/import-lists",
    tag = "Import Lists",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Configured import lists", body = [ImportListResponse]))
)]
async fn list_import_lists(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<ImportListResponse>>, ApiError> {
    principal.require_permission("system.settings")?;
    let items = state.runtime.import_lists.list().await?;
    Ok(Json(items.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/import-lists",
    tag = "Import Lists",
    request_body = CreateImportListBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Import list created", body = ImportListResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope)
    )
)]
async fn create_import_list(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Json(body): Json<CreateImportListBody>,
) -> Result<(StatusCode, Json<ImportListResponse>), ApiError> {
    principal.require_permission("system.settings")?;
    let created = state
        .runtime
        .import_lists
        .create_for_actor(
            CreateImportListInput {
                name: body.name,
                provider: body.provider,
                enabled: body.enabled,
                action: body.action,
                media_filter: body.media_filter,
                config: body.config,
                secret_override: body.secret_override,
                trakt_oauth_grant_id: body.trakt_oauth_grant_id,
                oauth_grant_id: body.oauth_grant_id,
                show_on_discover: body.show_on_discover,
                discover_sort_order: body.discover_sort_order,
                shared_with_users: body.shared_with_users,
                target_library_id: body.target_library_id,
                quality_profile_id: body.quality_profile_id,
                root_folder_id: body.root_folder_id,
                monitored: body.monitored,
                search_on_add: body.search_on_add,
                min_rating: body.min_rating,
                min_year: body.min_year,
                max_items_per_sync: body.max_items_per_sync,
                sync_interval_minutes: body.sync_interval_minutes,
                request_user_id: body.request_user_id,
                tag_ids: body.tag_ids,
            },
            Some(&principal),
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "import_list.created",
            Some("import_list"),
            &ctx,
            json!({
                "import_list_id": created.id.as_i64(),
                "name": created.name,
                "provider": created.provider.as_str(),
            }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(created.into())))
}

#[utoipa::path(
    get,
    path = "/import-lists/{id}",
    tag = "Import Lists",
    params(("id" = ImportListId, Path, description = "Import list ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Import list details", body = ImportListResponse),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn get_import_list(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<ImportListId>,
) -> Result<Json<ImportListResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let item = state.runtime.import_lists.get(id).await?;
    Ok(Json(item.into()))
}

#[utoipa::path(
    put,
    path = "/import-lists/{id}",
    tag = "Import Lists",
    params(("id" = ImportListId, Path, description = "Import list ID")),
    request_body = UpdateImportListBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Import list updated", body = ImportListResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn update_import_list(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<ImportListId>,
    Json(body): Json<UpdateImportListBody>,
) -> Result<Json<ImportListResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let updated = state
        .runtime
        .import_lists
        .update_for_actor(
            id,
            UpdateImportListInput {
                name: body.name,
                enabled: body.enabled,
                action: body.action,
                media_filter: body.media_filter,
                config: body.config,
                secret_override: body.secret_override,
                clear_secret: body.clear_secret,
                trakt_oauth_grant_id: body.trakt_oauth_grant_id,
                oauth_grant_id: body.oauth_grant_id,
                show_on_discover: body.show_on_discover,
                discover_sort_order: body.discover_sort_order,
                shared_with_users: body.shared_with_users,
                target_library_id: body.target_library_id,
                quality_profile_id: body.quality_profile_id,
                root_folder_id: body.root_folder_id,
                monitored: body.monitored,
                search_on_add: body.search_on_add,
                min_rating: body.min_rating,
                min_year: body.min_year,
                max_items_per_sync: body.max_items_per_sync,
                sync_interval_minutes: body.sync_interval_minutes,
                request_user_id: body.request_user_id,
                tag_ids: body.tag_ids,
            },
            Some(&principal),
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "import_list.updated",
            Some("import_list"),
            &ctx,
            json!({
                "import_list_id": id.as_i64(),
                "name": updated.name,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/import-lists/{id}",
    tag = "Import Lists",
    params(("id" = ImportListId, Path, description = "Import list ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 204, description = "Import list deleted"))
)]
async fn delete_import_list(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<ImportListId>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("system.settings")?;
    state.runtime.import_lists.delete(id).await?;
    state
        .record_audit(
            Some(principal.user_id),
            "import_list.deleted",
            Some("import_list"),
            &ctx,
            json!({ "import_list_id": id.as_i64() }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/import-lists/test",
    tag = "Import Lists",
    request_body = TestImportListBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Import list test succeeded", body = ImportListTestResponse),
        (status = 400, description = "Invalid configuration", body = ErrorEnvelope),
        (status = 503, description = "Provider unreachable", body = ErrorEnvelope)
    )
)]
async fn test_import_list(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Json(body): Json<TestImportListBody>,
) -> Result<Json<ImportListTestResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let override_key = body.secret_override.as_ref().map(|s| s.expose_secret());
    let grant_id = body
        .oauth_grant_id
        .as_deref()
        .or(body.trakt_oauth_grant_id.as_deref());
    let outcome = state
        .runtime
        .import_lists
        .test_list_for_actor(
            body.provider,
            &body.config,
            override_key,
            grant_id,
            body.saved_list_id,
            body.clear_secret.unwrap_or(false),
            Some(principal.user_id),
        )
        .await?;
    Ok(Json(outcome.into()))
}

#[utoipa::path(
    post,
    path = "/import-lists/{id}/sync",
    tag = "Import Lists",
    params(("id" = ImportListId, Path, description = "Import list ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 202, description = "Import list sync job queued", body = AsyncJobAcceptedResponse))
)]
async fn sync_import_list(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<ImportListId>,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("system.settings")?;
    let _ = state.runtime.import_lists.get(id).await?;
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_IMPORT_LIST_SYNC.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some(import_list_sync_dedup_key(id.as_i64())),
            priority: 5,
            payload: json!({ "import_list_id": id.as_i64() }),
            max_attempts: 2,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

#[utoipa::path(
    post,
    path = "/import-lists/sync-all",
    tag = "Import Lists",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 202, description = "Import lists sweep job queued", body = AsyncJobAcceptedResponse))
)]
async fn sync_all_import_lists(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("system.settings")?;
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_IMPORT_LIST_SYNC_ALL.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some(DEDUP_IMPORT_LIST_SYNC_ALL.to_string()),
            priority: 5,
            payload: json!({}),
            max_attempts: 2,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

#[utoipa::path(
    post,
    path = "/import-lists/providers/mdblist/browse",
    tag = "Import Lists",
    request_body = BrowseMdbListBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Available MDBList lists for selection", body = [MdbListSummary]),
        (status = 400, description = "MDBList API key or OAuth not configured", body = ErrorEnvelope)
    )
)]
async fn browse_mdblist_lists(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<BrowseMdbListBody>,
) -> Result<Json<Vec<MdbListSummary>>, ApiError> {
    principal.require_permission("system.settings")?;
    let scope = body.scope.as_deref().unwrap_or("user");
    let items = state
        .runtime
        .import_lists
        .browse_mdblist_lists(
            scope,
            principal.user_id,
            body.grant_id.as_deref(),
            body.saved_list_id,
            body.secret_override.as_ref().map(|s| s.expose_secret()),
        )
        .await?;
    Ok(Json(items))
}

#[utoipa::path(
    post,
    path = "/import-lists/providers/trakt/browse",
    tag = "Import Lists",
    request_body = BrowseTraktListsBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Available Trakt lists for selection", body = [TraktListSummary]),
        (status = 400, description = "Trakt Client ID or OAuth not configured", body = ErrorEnvelope)
    )
)]
async fn browse_trakt_lists(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<BrowseTraktListsBody>,
) -> Result<Json<Vec<TraktListSummary>>, ApiError> {
    principal.require_permission("system.settings")?;
    let scope = body.scope.as_deref().unwrap_or("trending");
    let items = state
        .runtime
        .import_lists
        .browse_trakt_lists(
            scope,
            principal.user_id,
            body.grant_id.as_deref(),
            body.saved_list_id,
        )
        .await?;
    Ok(Json(items))
}

#[utoipa::path(
    get,
    path = "/import-lists/oauth/providers",
    tag = "Import Lists",
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Available 1-click OAuth providers for Import Lists", body = ImportListOAuthProvidersResponse),
        (status = 403, description = "Requires interactive session and system.settings permission", body = ErrorEnvelope)
    )
)]
async fn get_import_list_oauth_providers(
    State(state): State<Arc<ServerState>>,
    SessionUser(principal): SessionUser,
) -> Result<Json<ImportListOAuthProvidersResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let caps = state.runtime.import_lists.get_oauth_providers().await;
    Ok(Json(caps.into()))
}

#[utoipa::path(
    post,
    path = "/import-lists/providers/{provider}/oauth/start",
    tag = "Import Lists",
    params(("provider" = ImportListProviderType, Path, description = "Import list provider type")),
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Unified OAuth flow started for Import List provider", body = ImportListOAuthStartResponse),
        (status = 400, description = "Provider does not support OAuth or relay is disabled", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive session and system.settings permission", body = ErrorEnvelope)
    )
)]
async fn start_provider_import_list_oauth(
    State(state): State<Arc<ServerState>>,
    SessionSystemSettings(principal): SessionSystemSettings,
    Path(provider): Path<ImportListProviderType>,
) -> Result<Json<ImportListOAuthStartResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let started = state
        .runtime
        .import_lists
        .start_provider_oauth(principal.user_id, provider)
        .await?;
    Ok(Json(started.into()))
}

#[utoipa::path(
    post,
    path = "/import-lists/providers/{provider}/oauth/poll",
    tag = "Import Lists",
    params(("provider" = ImportListProviderType, Path, description = "Import list provider type")),
    request_body = ImportListOAuthPollBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Unified OAuth poll outcome", body = ImportListOAuthPollResponse),
        (status = 400, description = "Invalid poll_id or saved_list_id", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive session and system.settings permission", body = ErrorEnvelope)
    )
)]
async fn poll_provider_import_list_oauth(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionSystemSettings(principal): SessionSystemSettings,
    Path(provider): Path<ImportListProviderType>,
    Json(body): Json<ImportListOAuthPollBody>,
) -> Result<Json<ImportListOAuthPollResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let saved_list_id = body.saved_list_id;
    let polled = state
        .runtime
        .import_lists
        .poll_provider_oauth(principal.user_id, provider, &body.poll_id, saved_list_id)
        .await?;
    if polled.status == "authorized"
        && let Some(lid) = saved_list_id
    {
        state
            .record_audit(
                Some(principal.user_id),
                "import_list.oauth_updated",
                Some("import_list"),
                &ctx,
                json!({
                    "import_list_id": lid.as_i64(),
                    "provider": provider.as_str(),
                    "username": polled.username,
                }),
            )
            .await;
    }
    Ok(Json(polled.into()))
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

#[utoipa::path(
    get,
    path = "/import-lists/multi-user-status",
    tag = "Import Lists",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Multi-user Import List banner status", body = MultiUserImportListStatusResponse)
    )
)]
async fn get_multi_user_status(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(principal): RequireSystemSettings,
) -> Result<Json<MultiUserImportListStatusResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let status = state.runtime.import_lists.get_multi_user_status().await?;
    Ok(Json(status.into()))
}

#[utoipa::path(
    post,
    path = "/import-lists/multi-user-sharing",
    tag = "Import Lists",
    request_body = MultiUserSharingBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Updated multi-user Import List sharing status", body = MultiUserImportListStatusResponse),
        (status = 403, description = "Requires interactive session and system.settings permission", body = ErrorEnvelope)
    )
)]
async fn apply_multi_user_sharing(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionSystemSettings(principal): SessionSystemSettings,
    Json(body): Json<MultiUserSharingBody>,
) -> Result<Json<MultiUserImportListStatusResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let mode_dto = body.mode;
    let status = state
        .runtime
        .import_lists
        .apply_multi_user_sharing_mode(mode_dto.into())
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "import_list.multi_user_sharing_updated",
            Some("import_list"),
            &ctx,
            json!({ "mode": mode_dto }),
        )
        .await;
    Ok(Json(status.into()))
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_import_lists, create_import_list))
        .routes(routes!(get_multi_user_status))
        .routes(routes!(apply_multi_user_sharing))
        .routes(routes!(
            get_import_list,
            update_import_list,
            delete_import_list
        ))
        .routes(routes!(test_import_list))
        .routes(routes!(sync_import_list))
        .routes(routes!(sync_all_import_lists))
        .routes(routes!(browse_mdblist_lists))
        .routes(routes!(get_import_list_oauth_providers))
        .routes(routes!(start_provider_import_list_oauth))
        .routes(routes!(poll_provider_import_list_oauth))
        .routes(routes!(browse_trakt_lists))
}
