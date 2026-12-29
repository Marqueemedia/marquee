//! Indexer CRUD, capability testing, and health-reset HTTP handlers (`/indexers`, `/indexers/{id}*`).
//!
//! Owns vector bound enforcement, secret-redacted audit logging, and per-user rate limiting while
//! delegating persistence and probing to `marquee-core::acquisition`.
//! Does *not* own search/sync/sweep routes (`indexers::search`).
//! Invariants: every endpoint enforces `RequireSystemSettings` pre-Path/pre-body and uses `JsonObject`.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde_json::json;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_domain::IndexerId;
use marquee_integrations::IndexerCapabilities;
use marquee_integrations::http::redact_url_secrets;

use super::super::{MAX_CATEGORIES, MAX_TAG_IDS, validate_vec_bound};
use super::{IndexerResponse, SaveIndexerBody, TestIndexerConfigBody};
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{RequireSystemSettings, ServerState};
use crate::proxy::RequestContext;

#[utoipa::path(
    get,
    path = "/indexers",
    tag = "Indexers",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "List indexers", body = [IndexerResponse]),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn list_indexers(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(principal): RequireSystemSettings,
) -> Result<Json<Vec<IndexerResponse>>, ApiError> {
    state
        .check_interactive_rate_limit("indexers.list", principal.user_id)
        .await?;
    let rows = state.runtime.acquisition.list_indexers().await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/indexers",
    tag = "Indexers",
    request_body = SaveIndexerBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Indexer created", body = IndexerResponse),
        (status = 400, description = "Invalid request", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn create_indexer(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<SaveIndexerBody>,
) -> Result<(StatusCode, Json<IndexerResponse>), ApiError> {
    state
        .check_interactive_rate_limit("indexers.create", principal.user_id)
        .await?;
    validate_vec_bound("categories", body.categories.len(), MAX_CATEGORIES)?;
    validate_vec_bound("tag_ids", body.tag_ids.len(), MAX_TAG_IDS)?;
    let saved = state.runtime.acquisition.create_indexer(body.into()).await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.indexer_created",
            None,
            &ctx,
            json!({
                "id": saved.id.as_i64(),
                "name": saved.name,
                "protocol": saved.protocol,
                "base_url": redact_url_secrets(&saved.base_url),
            }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(saved.into())))
}

#[utoipa::path(
    get,
    path = "/indexers/{id}",
    tag = "Indexers",
    params(("id" = IndexerId, Path, description = "Indexer ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Indexer detail", body = IndexerResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn get_indexer(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
) -> Result<Json<IndexerResponse>, ApiError> {
    state
        .check_interactive_rate_limit("indexers.read", principal.user_id)
        .await?;
    let row = state
        .runtime
        .acquisition
        .get_indexer(IndexerId::new(id))
        .await?;
    Ok(Json(row.into()))
}

#[utoipa::path(
    patch,
    path = "/indexers/{id}",
    tag = "Indexers",
    params(("id" = IndexerId, Path, description = "Indexer ID")),
    request_body = SaveIndexerBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Indexer updated", body = IndexerResponse),
        (status = 400, description = "Invalid request", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn update_indexer(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<SaveIndexerBody>,
) -> Result<Json<IndexerResponse>, ApiError> {
    state
        .check_interactive_rate_limit("indexers.update", principal.user_id)
        .await?;
    validate_vec_bound("categories", body.categories.len(), MAX_CATEGORIES)?;
    validate_vec_bound("tag_ids", body.tag_ids.len(), MAX_TAG_IDS)?;
    let updated = state
        .runtime
        .acquisition
        .update_indexer(IndexerId::new(id), body.into())
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.indexer_updated",
            None,
            &ctx,
            json!({
                "id": updated.id.as_i64(),
                "name": updated.name,
                "protocol": updated.protocol,
                "base_url": redact_url_secrets(&updated.base_url),
                "enabled": updated.enabled,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/indexers/{id}",
    tag = "Indexers",
    params(("id" = IndexerId, Path, description = "Indexer ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Indexer deleted"),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn delete_indexer(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state
        .check_interactive_rate_limit("indexers.delete", principal.user_id)
        .await?;
    state
        .runtime
        .acquisition
        .delete_indexer(IndexerId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.indexer_deleted",
            None,
            &ctx,
            json!({ "id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/indexers/{id}/test",
    tag = "Indexers",
    params(("id" = IndexerId, Path, description = "Indexer ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Indexer capabilities probe result", body = IndexerCapabilities),
        (status = 400, description = "Probe failed", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn test_indexer(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
) -> Result<Json<IndexerCapabilities>, ApiError> {
    state
        .check_ops_rate_limit("indexers.test", principal.user_id)
        .await?;
    let caps = state
        .runtime
        .acquisition
        .test_indexer(IndexerId::new(id))
        .await?;
    Ok(Json(caps))
}

#[utoipa::path(
    post,
    path = "/indexers/test",
    tag = "Indexers",
    request_body = TestIndexerConfigBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Unsaved indexer capability test result", body = IndexerCapabilities),
        (status = 400, description = "Invalid request or probe failed", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Referenced indexer not found", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn test_indexer_config(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<TestIndexerConfigBody>,
) -> Result<Json<IndexerCapabilities>, ApiError> {
    state
        .check_ops_rate_limit("indexers.test_config", principal.user_id)
        .await?;
    let caps = state
        .runtime
        .acquisition
        .test_indexer_config(
            body.id,
            body.protocol,
            &body.base_url,
            body.api_path,
            body.api_key,
            body.allow_insecure_tls,
            body.additional_params,
            body.use_proxy,
        )
        .await?;
    Ok(Json(caps))
}

#[utoipa::path(
    post,
    path = "/indexers/{id}/reset-health",
    tag = "Indexers",
    params(("id" = IndexerId, Path, description = "Indexer ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Indexer health reset", body = IndexerResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn reset_indexer_health(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
) -> Result<Json<IndexerResponse>, ApiError> {
    state
        .check_interactive_rate_limit("indexers.reset_health", principal.user_id)
        .await?;
    let updated = state
        .runtime
        .acquisition
        .reset_indexer_health(IndexerId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.indexer_health_reset",
            None,
            &ctx,
            json!({ "id": id }),
        )
        .await;
    Ok(Json(updated.into()))
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_indexers, create_indexer))
        .routes(routes!(test_indexer_config))
        .routes(routes!(get_indexer, update_indexer, delete_indexer))
        .routes(routes!(test_indexer))
        .routes(routes!(reset_indexer_health))
}
