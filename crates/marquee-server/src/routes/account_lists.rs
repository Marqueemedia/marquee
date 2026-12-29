//! Self-service personal Import Lists & shared server list Show/Hide HTTP routes (`/account/lists/*`).
//!
//! Owns personal list CRUD, test/sync triggers, OAuth start/poll, MDBList/Trakt pickers, and
//! shared server list visibility overrides via `marquee-core::import_lists`.
//! Invariants: all routes require interactive `SessionUser` (rejecting API keys); personal list
//! routes require `lists.personal`; mutations and outbound ops are rate-limited.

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

use marquee_core::jobs::import_list_sync_dedup_key;
use marquee_core::{
    AccountListsOverview, CreatePersonalImportListInput, EnqueueJobRequest, JOB_IMPORT_LIST_SYNC,
    SharedImportListPreferenceView, UpdatePersonalImportListInput,
};
use marquee_domain::{
    ImportListAction, ImportListId, ImportListMediaFilter, ImportListProviderType, QueueClass,
};
use marquee_integrations::{MdbListSummary, TraktListSummary};

use super::import_lists::{
    BrowseMdbListBody, BrowseTraktListsBody, ImportListOAuthPollBody,
    ImportListOAuthPollResponse, ImportListOAuthProvidersResponse, ImportListOAuthStartResponse,
    ImportListResponse, ImportListTestResponse, TestImportListBody, default_max_items,
    default_sort_order, default_sync_interval, default_true,
};
use super::jobs::AsyncJobAcceptedResponse;
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{ServerState, SessionPersonalLists, SessionUser};
use crate::proxy::RequestContext;

#[derive(Debug, Serialize, ToSchema)]
pub struct SharedImportListPreferenceResponse {
    pub id: ImportListId,
    pub name: String,
    pub provider: ImportListProviderType,
    pub item_count: i32,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub hidden: bool,
    pub shared_with_users: bool,
}

impl From<SharedImportListPreferenceView> for SharedImportListPreferenceResponse {
    fn from(v: SharedImportListPreferenceView) -> Self {
        Self {
            id: v.id,
            name: v.name,
            provider: v.provider,
            item_count: v.item_count,
            last_synced_at: v.last_synced_at,
            hidden: v.hidden,
            shared_with_users: v.shared_with_users,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AccountListsOverviewResponse {
    pub personal_lists_enabled: bool,
    pub max_personal_lists: i32,
    pub lists: Vec<ImportListResponse>,
    pub shared_lists: Vec<SharedImportListPreferenceResponse>,
}

impl From<AccountListsOverview> for AccountListsOverviewResponse {
    fn from(v: AccountListsOverview) -> Self {
        Self {
            personal_lists_enabled: v.personal_lists_enabled,
            max_personal_lists: v.max_personal_lists,
            lists: v.lists.into_iter().map(Into::into).collect(),
            shared_lists: v.shared_lists.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Deserialize, ToSchema)]
pub struct CreateAccountListBody {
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
    pub oauth_grant_id: Option<String>,
    #[serde(default = "default_true")]
    pub show_on_discover: bool,
    #[serde(default = "default_sort_order")]
    pub discover_sort_order: i32,
    pub min_rating: Option<f64>,
    pub min_year: Option<i32>,
    #[serde(default = "default_max_items")]
    pub max_items_per_sync: i32,
    #[serde(default = "default_sync_interval")]
    pub sync_interval_minutes: i32,
}

impl fmt::Debug for CreateAccountListBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateAccountListBody")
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
pub struct UpdateAccountListBody {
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
    pub oauth_grant_id: Option<String>,
    #[serde(default = "default_true")]
    pub show_on_discover: bool,
    #[serde(default = "default_sort_order")]
    pub discover_sort_order: i32,
    pub min_rating: Option<f64>,
    pub min_year: Option<i32>,
    #[serde(default = "default_max_items")]
    pub max_items_per_sync: i32,
    #[serde(default = "default_sync_interval")]
    pub sync_interval_minutes: i32,
}

impl fmt::Debug for UpdateAccountListBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpdateAccountListBody")
            .field("name", &self.name)
            .field(
                "secret_override",
                &self.secret_override.as_ref().map(|_| "[REDACTED]"),
            )
            .field("clear_secret", &self.clear_secret)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SharedListVisibilityBody {
    pub hidden: bool,
}

#[utoipa::path(
    get,
    path = "/account/lists",
    tag = "Account",
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Caller's personal lists and visible shared server lists", body = AccountListsOverviewResponse),
        (status = 403, description = "Interactive session required", body = ErrorEnvelope)
    )
)]
async fn list_account_lists(
    State(state): State<Arc<ServerState>>,
    SessionUser(principal): SessionUser,
) -> Result<Json<AccountListsOverviewResponse>, ApiError> {
    let overview = state
        .runtime
        .import_lists
        .list_account_lists(&principal)
        .await?;
    Ok(Json(overview.into()))
}

#[utoipa::path(
    post,
    path = "/account/lists",
    tag = "Account",
    request_body = CreateAccountListBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 201, description = "Personal import list created", body = ImportListResponse),
        (status = 400, description = "Validation error or limit reached", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive session and lists.personal", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn create_account_list(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionPersonalLists(principal): SessionPersonalLists,
    JsonObject(body): JsonObject<CreateAccountListBody>,
) -> Result<(StatusCode, Json<ImportListResponse>), ApiError> {
    state
        .check_interactive_rate_limit("account_lists.create", principal.user_id)
        .await?;
    let created = state
        .runtime
        .import_lists
        .create_personal(
            CreatePersonalImportListInput {
                name: body.name,
                provider: body.provider,
                enabled: body.enabled,
                action: body.action,
                media_filter: body.media_filter,
                config: body.config,
                secret_override: body.secret_override,
                oauth_grant_id: body.oauth_grant_id,
                show_on_discover: body.show_on_discover,
                discover_sort_order: body.discover_sort_order,
                min_rating: body.min_rating,
                min_year: body.min_year,
                max_items_per_sync: body.max_items_per_sync,
                sync_interval_minutes: body.sync_interval_minutes,
            },
            &principal,
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "account_list.created",
            Some("import_list"),
            &ctx,
            json!({
                "import_list_id": created.id.as_i64(),
                "provider": created.provider.as_str(),
            }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(created.into())))
}

#[utoipa::path(
    get,
    path = "/account/lists/{id}",
    tag = "Account",
    params(("id" = ImportListId, Path, description = "Personal import list ID")),
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Personal import list details", body = ImportListResponse),
        (status = 403, description = "Requires interactive session and lists.personal", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn get_account_list(
    State(state): State<Arc<ServerState>>,
    SessionPersonalLists(principal): SessionPersonalLists,
    Path(id): Path<ImportListId>,
) -> Result<Json<ImportListResponse>, ApiError> {
    let item = state
        .runtime
        .import_lists
        .get_personal(id, &principal)
        .await?;
    Ok(Json(item.into()))
}

#[utoipa::path(
    put,
    path = "/account/lists/{id}",
    tag = "Account",
    params(("id" = ImportListId, Path, description = "Personal import list ID")),
    request_body = UpdateAccountListBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Personal import list updated", body = ImportListResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive session and lists.personal", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn update_account_list(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionPersonalLists(principal): SessionPersonalLists,
    Path(id): Path<ImportListId>,
    JsonObject(body): JsonObject<UpdateAccountListBody>,
) -> Result<Json<ImportListResponse>, ApiError> {
    state
        .check_interactive_rate_limit("account_lists.update", principal.user_id)
        .await?;
    let updated = state
        .runtime
        .import_lists
        .update_personal(
            id,
            UpdatePersonalImportListInput {
                name: body.name,
                enabled: body.enabled,
                action: body.action,
                media_filter: body.media_filter,
                config: body.config,
                secret_override: body.secret_override,
                clear_secret: body.clear_secret,
                oauth_grant_id: body.oauth_grant_id,
                show_on_discover: body.show_on_discover,
                discover_sort_order: body.discover_sort_order,
                min_rating: body.min_rating,
                min_year: body.min_year,
                max_items_per_sync: body.max_items_per_sync,
                sync_interval_minutes: body.sync_interval_minutes,
            },
            &principal,
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "account_list.updated",
            Some("import_list"),
            &ctx,
            json!({
                "import_list_id": updated.id.as_i64(),
                "provider": updated.provider.as_str(),
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/account/lists/{id}",
    tag = "Account",
    params(("id" = ImportListId, Path, description = "Personal import list ID")),
    security(("CookieAuth" = [])),
    responses(
        (status = 204, description = "Personal import list deleted"),
        (status = 403, description = "Requires interactive session and lists.personal", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn delete_account_list(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionPersonalLists(principal): SessionPersonalLists,
    Path(id): Path<ImportListId>,
) -> Result<StatusCode, ApiError> {
    state
        .check_interactive_rate_limit("account_lists.delete", principal.user_id)
        .await?;
    state
        .runtime
        .import_lists
        .delete_personal(id, &principal)
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "account_list.deleted",
            Some("import_list"),
            &ctx,
            json!({ "import_list_id": id.as_i64() }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/account/lists/test",
    tag = "Account",
    request_body = TestImportListBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Personal import list connectivity test outcome", body = ImportListTestResponse),
        (status = 400, description = "Invalid configuration", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive session and lists.personal", body = ErrorEnvelope),
        (status = 404, description = "Saved list not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope),
        (status = 503, description = "Provider unreachable", body = ErrorEnvelope)
    )
)]
async fn test_account_list(
    State(state): State<Arc<ServerState>>,
    SessionPersonalLists(principal): SessionPersonalLists,
    JsonObject(body): JsonObject<TestImportListBody>,
) -> Result<Json<ImportListTestResponse>, ApiError> {
    state
        .check_ops_rate_limit("account_lists.test", principal.user_id)
        .await?;
    let override_key = body.secret_override.as_ref().map(|s| s.expose_secret());
    let grant_id = body
        .oauth_grant_id
        .as_deref()
        .or(body.trakt_oauth_grant_id.as_deref());
    let outcome = state
        .runtime
        .import_lists
        .test_personal_list(
            body.provider,
            &body.config,
            override_key,
            grant_id,
            body.saved_list_id,
            body.clear_secret.unwrap_or(false),
            principal.user_id,
        )
        .await?;
    Ok(Json(outcome.into()))
}

#[utoipa::path(
    post,
    path = "/account/lists/{id}/sync",
    tag = "Account",
    params(("id" = ImportListId, Path, description = "Personal import list ID")),
    security(("CookieAuth" = [])),
    responses(
        (status = 202, description = "Personal import list sync job queued", body = AsyncJobAcceptedResponse),
        (status = 403, description = "Requires interactive session and lists.personal", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn sync_account_list(
    State(state): State<Arc<ServerState>>,
    SessionPersonalLists(principal): SessionPersonalLists,
    Path(id): Path<ImportListId>,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    state
        .check_ops_rate_limit("account_lists.sync", principal.user_id)
        .await?;
    let _ = state
        .runtime
        .import_lists
        .get_personal(id, &principal)
        .await?;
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
    get,
    path = "/account/lists/oauth/providers",
    tag = "Account",
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Available 1-click OAuth providers for personal lists", body = ImportListOAuthProvidersResponse),
        (status = 403, description = "Requires interactive session and lists.personal", body = ErrorEnvelope)
    )
)]
async fn get_account_list_oauth_providers(
    State(state): State<Arc<ServerState>>,
    SessionPersonalLists(_principal): SessionPersonalLists,
) -> Result<Json<ImportListOAuthProvidersResponse>, ApiError> {
    let caps = state.runtime.import_lists.get_oauth_providers().await;
    Ok(Json(caps.into()))
}

#[utoipa::path(
    post,
    path = "/account/lists/providers/{provider}/oauth/start",
    tag = "Account",
    params(("provider" = ImportListProviderType, Path, description = "Import list provider type")),
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Personal list OAuth flow started", body = ImportListOAuthStartResponse),
        (status = 400, description = "Provider does not support OAuth or relay is disabled", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive session and lists.personal", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope),
        (status = 503, description = "Upstream OAuth service unavailable", body = ErrorEnvelope)
    )
)]
async fn start_account_list_oauth(
    State(state): State<Arc<ServerState>>,
    SessionPersonalLists(principal): SessionPersonalLists,
    Path(provider): Path<ImportListProviderType>,
) -> Result<Json<ImportListOAuthStartResponse>, ApiError> {
    state
        .check_ops_rate_limit("account_lists.oauth_start", principal.user_id)
        .await?;
    let started = state
        .runtime
        .import_lists
        .start_provider_oauth(principal.user_id, provider)
        .await?;
    Ok(Json(started.into()))
}

#[utoipa::path(
    post,
    path = "/account/lists/providers/{provider}/oauth/poll",
    tag = "Account",
    params(("provider" = ImportListProviderType, Path, description = "Import list provider type")),
    request_body = ImportListOAuthPollBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Personal list OAuth poll outcome", body = ImportListOAuthPollResponse),
        (status = 400, description = "Invalid poll_id or saved_list_id", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive session and lists.personal", body = ErrorEnvelope),
        (status = 404, description = "Saved list not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope),
        (status = 503, description = "Upstream OAuth service unavailable", body = ErrorEnvelope)
    )
)]
async fn poll_account_list_oauth(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionPersonalLists(principal): SessionPersonalLists,
    Path(provider): Path<ImportListProviderType>,
    JsonObject(body): JsonObject<ImportListOAuthPollBody>,
) -> Result<Json<ImportListOAuthPollResponse>, ApiError> {
    state
        .check_interactive_rate_limit("account_lists.oauth_poll", principal.user_id)
        .await?;
    let saved_list_id = body.saved_list_id;
    let polled = state
        .runtime
        .import_lists
        .poll_personal_provider_oauth(principal.user_id, provider, &body.poll_id, saved_list_id)
        .await?;
    if polled.status == "authorized" {
        if let Some(lid) = saved_list_id {
            state
                .record_audit(
                    Some(principal.user_id),
                    "account_list.oauth_updated",
                    Some("import_list"),
                    &ctx,
                    json!({
                        "import_list_id": lid.as_i64(),
                        "provider": provider.as_str(),
                        "username": polled.username,
                    }),
                )
                .await;
        } else {
            state
                .record_audit(
                    Some(principal.user_id),
                    "account_list.oauth_authorized",
                    Some("import_list"),
                    &ctx,
                    json!({
                        "provider": provider.as_str(),
                        "username": polled.username,
                    }),
                )
                .await;
        }
    }
    Ok(Json(polled.into()))
}

#[utoipa::path(
    post,
    path = "/account/lists/providers/mdblist/browse",
    tag = "Account",
    request_body = BrowseMdbListBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Available MDBList lists for selection", body = [MdbListSummary]),
        (status = 400, description = "MDBList API key or OAuth not configured", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive session and lists.personal", body = ErrorEnvelope),
        (status = 404, description = "Saved list not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope),
        (status = 503, description = "Upstream unreachable", body = ErrorEnvelope)
    )
)]
async fn browse_account_mdblist_lists(
    State(state): State<Arc<ServerState>>,
    SessionPersonalLists(principal): SessionPersonalLists,
    JsonObject(body): JsonObject<BrowseMdbListBody>,
) -> Result<Json<Vec<MdbListSummary>>, ApiError> {
    state
        .check_ops_rate_limit("account_lists.browse_mdblist", principal.user_id)
        .await?;
    let scope = body.scope.as_deref().unwrap_or("user");
    let items = state
        .runtime
        .import_lists
        .browse_personal_mdblist_lists(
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
    path = "/account/lists/providers/trakt/browse",
    tag = "Account",
    request_body = BrowseTraktListsBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Available Trakt lists for selection", body = [TraktListSummary]),
        (status = 400, description = "Trakt Client ID or OAuth not configured", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive session and lists.personal", body = ErrorEnvelope),
        (status = 404, description = "Saved list not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope),
        (status = 503, description = "Upstream unreachable", body = ErrorEnvelope)
    )
)]
async fn browse_account_trakt_lists(
    State(state): State<Arc<ServerState>>,
    SessionPersonalLists(principal): SessionPersonalLists,
    JsonObject(body): JsonObject<BrowseTraktListsBody>,
) -> Result<Json<Vec<TraktListSummary>>, ApiError> {
    state
        .check_ops_rate_limit("account_lists.browse_trakt", principal.user_id)
        .await?;
    let scope = body.scope.as_deref().unwrap_or("trending");
    let items = state
        .runtime
        .import_lists
        .browse_personal_trakt_lists(
            scope,
            principal.user_id,
            body.grant_id.as_deref(),
            body.saved_list_id,
        )
        .await?;
    Ok(Json(items))
}

#[utoipa::path(
    put,
    path = "/account/lists/shared/{id}/visibility",
    tag = "Account",
    params(("id" = ImportListId, Path, description = "Shared global import list ID")),
    request_body = SharedListVisibilityBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 204, description = "Visibility preference saved"),
        (status = 400, description = "Invalid payload", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn set_shared_list_visibility(
    State(state): State<Arc<ServerState>>,
    SessionUser(principal): SessionUser,
    Path(id): Path<ImportListId>,
    JsonObject(body): JsonObject<SharedListVisibilityBody>,
) -> Result<StatusCode, ApiError> {
    state
        .check_interactive_rate_limit("account_lists.visibility", principal.user_id)
        .await?;
    state
        .runtime
        .import_lists
        .set_shared_list_visibility(id, body.hidden, &principal)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_account_lists, create_account_list))
        .routes(routes!(
            get_account_list,
            update_account_list,
            delete_account_list
        ))
        .routes(routes!(test_account_list))
        .routes(routes!(sync_account_list))
        .routes(routes!(get_account_list_oauth_providers))
        .routes(routes!(start_account_list_oauth))
        .routes(routes!(poll_account_list_oauth))
        .routes(routes!(browse_account_mdblist_lists))
        .routes(routes!(browse_account_trakt_lists))
        .routes(routes!(set_shared_list_visibility))
}
