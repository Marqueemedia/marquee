//! OAuth capability discovery, start/poll, and MDBList/Trakt browse routes for global Import Lists.
//!
//! Owns `/import-lists/oauth/providers`, `/import-lists/providers/{provider}/oauth/{start,poll}`,
//! and `/import-lists/providers/{mdblist,trakt}/browse`. Does *not* own global CRUD, sync triggers,
//! or multi-user sharing (`import_lists::mod`).
//! Invariants: OAuth discovery/start/poll require interactive `SessionUser` + `system.settings`;
//! browse routes use `POST` (may carry secret overrides or rotate expiring OAuth refresh tokens).

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State},
};
use secrecy::ExposeSecret;
use serde_json::json;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_domain::ImportListProviderType;
use marquee_integrations::{MdbListSummary, TraktListSummary};

use super::dto::{
    BrowseMdbListBody, BrowseTraktListsBody, ImportListOAuthPollBody,
    ImportListOAuthPollResponse, ImportListOAuthProvidersResponse, ImportListOAuthStartResponse,
};
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{RequireSystemSettings, ServerState, SessionSystemSettings};
use crate::proxy::RequestContext;

#[utoipa::path(
    post,
    path = "/import-lists/providers/mdblist/browse",
    tag = "Import Lists",
    request_body = BrowseMdbListBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Available MDBList lists for selection", body = [MdbListSummary]),
        (status = 400, description = "MDBList API key or OAuth not configured", body = ErrorEnvelope),
        (status = 403, description = "Requires system.settings permission", body = ErrorEnvelope),
        (status = 404, description = "Saved list not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope),
        (status = 503, description = "Upstream unreachable", body = ErrorEnvelope)
    )
)]
async fn browse_mdblist_lists(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<BrowseMdbListBody>,
) -> Result<Json<Vec<MdbListSummary>>, ApiError> {
    state
        .check_ops_rate_limit("import_list.browse_mdblist", principal.user_id)
        .await?;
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
        (status = 400, description = "Trakt Client ID or OAuth not configured", body = ErrorEnvelope),
        (status = 403, description = "Requires system.settings permission", body = ErrorEnvelope),
        (status = 404, description = "Saved list not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope),
        (status = 503, description = "Upstream unreachable", body = ErrorEnvelope)
    )
)]
async fn browse_trakt_lists(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<BrowseTraktListsBody>,
) -> Result<Json<Vec<TraktListSummary>>, ApiError> {
    state
        .check_ops_rate_limit("import_list.browse_trakt", principal.user_id)
        .await?;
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
    SessionSystemSettings(_principal): SessionSystemSettings,
) -> Result<Json<ImportListOAuthProvidersResponse>, ApiError> {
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
        (status = 403, description = "Requires interactive session and system.settings permission", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope),
        (status = 503, description = "Upstream OAuth service unavailable", body = ErrorEnvelope)
    )
)]
async fn start_provider_import_list_oauth(
    State(state): State<Arc<ServerState>>,
    SessionSystemSettings(principal): SessionSystemSettings,
    Path(provider): Path<ImportListProviderType>,
) -> Result<Json<ImportListOAuthStartResponse>, ApiError> {
    state
        .check_ops_rate_limit("import_list.oauth_start", principal.user_id)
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
    path = "/import-lists/providers/{provider}/oauth/poll",
    tag = "Import Lists",
    params(("provider" = ImportListProviderType, Path, description = "Import list provider type")),
    request_body = ImportListOAuthPollBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Unified OAuth poll outcome", body = ImportListOAuthPollResponse),
        (status = 400, description = "Invalid poll_id or saved_list_id", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive session and system.settings permission", body = ErrorEnvelope),
        (status = 404, description = "Saved list not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope),
        (status = 503, description = "Upstream OAuth service unavailable", body = ErrorEnvelope)
    )
)]
async fn poll_provider_import_list_oauth(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionSystemSettings(principal): SessionSystemSettings,
    Path(provider): Path<ImportListProviderType>,
    JsonObject(body): JsonObject<ImportListOAuthPollBody>,
) -> Result<Json<ImportListOAuthPollResponse>, ApiError> {
    state
        .check_interactive_rate_limit("import_list.oauth_poll", principal.user_id)
        .await?;
    let saved_list_id = body.saved_list_id;
    let polled = state
        .runtime
        .import_lists
        .poll_provider_oauth(principal.user_id, provider, &body.poll_id, saved_list_id)
        .await?;
    if polled.status == "authorized" {
        if let Some(lid) = saved_list_id {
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
        } else {
            state
                .record_audit(
                    Some(principal.user_id),
                    "import_list.oauth_authorized",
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

pub(super) fn oauth_router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(browse_mdblist_lists))
        .routes(routes!(get_import_list_oauth_providers))
        .routes(routes!(start_provider_import_list_oauth))
        .routes(routes!(poll_provider_import_list_oauth))
        .routes(routes!(browse_trakt_lists))
}
