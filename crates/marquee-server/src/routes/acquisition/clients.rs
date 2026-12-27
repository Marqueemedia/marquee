//! Download client and remote path mapping HTTP routes (`/downloads/clients/*`, `/downloads/mappings/*`).
//!
//! Owns DTO mapping, secret/URL redaction in `Debug` and audits, and rate limiting while
//! delegating CRUD and connection tests to `marquee-core::acquisition`.
//! Invariants: every endpoint enforces `RequireSystemSettings` pre-Path/pre-body and uses
//! `JsonObject` for JSON payloads.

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
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{
    DownloadClientView, RemotePathMappingView, SaveDownloadClientInput, SaveRemotePathMappingInput,
};
use marquee_domain::{
    DownloadClientId, DownloadClientOptions, DownloadClientType, DownloadProtocol,
    RemotePathMappingId, TagId,
};
use marquee_integrations::ClientTestResult;
use marquee_integrations::http::redact_url_secrets;

use super::{MAX_TAG_IDS, default_true, validate_vec_bound};
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{RequireSystemSettings, ServerState};
use crate::proxy::RequestContext;

#[derive(Debug, Serialize, ToSchema)]
pub struct DownloadClientResponse {
    pub id: DownloadClientId,
    pub name: String,
    pub client_type: DownloadClientType,
    pub protocol: DownloadProtocol,
    pub base_url: String,
    pub username: Option<String>,
    pub has_secret: bool,
    pub category_movies: String,
    pub category_tv: String,
    pub category_anime: String,
    pub priority: i32,
    pub enabled: bool,
    pub remove_completed: bool,
    pub remove_failed: bool,
    pub add_paused: bool,
    pub ignore_tls_errors: bool,
    pub seed_relocate_path: Option<String>,
    pub options: DownloadClientOptions,
    pub tag_ids: Vec<TagId>,
    pub source: String,
    pub last_error: Option<String>,
    pub last_checked_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<DownloadClientView> for DownloadClientResponse {
    fn from(v: DownloadClientView) -> Self {
        Self {
            id: v.id,
            name: v.name,
            client_type: v.client_type,
            protocol: v.protocol,
            base_url: v.base_url,
            username: v.username,
            has_secret: v.has_secret,
            category_movies: v.category_movies,
            category_tv: v.category_tv,
            category_anime: v.category_anime,
            priority: v.priority,
            enabled: v.enabled,
            remove_completed: v.remove_completed,
            remove_failed: v.remove_failed,
            add_paused: v.add_paused,
            ignore_tls_errors: v.ignore_tls_errors,
            seed_relocate_path: v.seed_relocate_path,
            options: v.options,
            tag_ids: v.tag_ids,
            source: v.source,
            last_error: v.last_error,
            last_checked_at: v.last_checked_at,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Deserialize, ToSchema)]
pub struct SaveDownloadClientBody {
    pub name: String,
    pub client_type: DownloadClientType,
    pub base_url: String,
    pub username: Option<String>,
    #[schema(value_type = Option<String>)]
    pub secret: Option<SecretString>,
    pub category_movies: Option<String>,
    pub category_tv: Option<String>,
    pub category_anime: Option<String>,
    #[serde(default)]
    pub priority: i32,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub remove_completed: bool,
    #[serde(default = "default_true")]
    pub remove_failed: bool,
    #[serde(default)]
    pub add_paused: bool,
    #[serde(default)]
    pub ignore_tls_errors: bool,
    pub seed_relocate_path: Option<String>,
    #[serde(default)]
    pub options: DownloadClientOptions,
    #[serde(default)]
    pub tag_ids: Vec<TagId>,
}

impl fmt::Debug for SaveDownloadClientBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SaveDownloadClientBody")
            .field("name", &self.name)
            .field("client_type", &self.client_type)
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("username", &self.username)
            .field("secret", &self.secret.as_ref().map(|_| "[REDACTED]"))
            .finish_non_exhaustive()
    }
}

impl From<SaveDownloadClientBody> for SaveDownloadClientInput {
    fn from(b: SaveDownloadClientBody) -> Self {
        Self {
            name: b.name,
            client_type: b.client_type,
            base_url: b.base_url,
            username: b.username,
            secret: b.secret.map(|s| s.expose_secret().to_string()),
            category_movies: b.category_movies,
            category_tv: b.category_tv,
            category_anime: b.category_anime,
            priority: b.priority,
            enabled: b.enabled,
            remove_completed: b.remove_completed,
            remove_failed: b.remove_failed,
            add_paused: b.add_paused,
            ignore_tls_errors: b.ignore_tls_errors,
            seed_relocate_path: b.seed_relocate_path,
            options: b.options,
            tag_ids: b.tag_ids,
        }
    }
}

#[derive(Deserialize, ToSchema)]
pub struct TestDownloadClientConfigBody {
    pub id: Option<DownloadClientId>,
    pub client_type: DownloadClientType,
    pub base_url: String,
    pub username: Option<String>,
    #[schema(value_type = Option<String>)]
    pub secret: Option<SecretString>,
    #[serde(default)]
    pub ignore_tls_errors: bool,
    pub seed_relocate_path: Option<String>,
}

impl fmt::Debug for TestDownloadClientConfigBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestDownloadClientConfigBody")
            .field("id", &self.id)
            .field("client_type", &self.client_type)
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("username", &self.username)
            .field("secret", &self.secret.as_ref().map(|_| "[REDACTED]"))
            .field("ignore_tls_errors", &self.ignore_tls_errors)
            .field("seed_relocate_path", &self.seed_relocate_path)
            .finish()
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RemotePathMappingResponse {
    pub id: RemotePathMappingId,
    pub host: String,
    pub remote_path: String,
    pub local_path: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<RemotePathMappingView> for RemotePathMappingResponse {
    fn from(v: RemotePathMappingView) -> Self {
        Self {
            id: v.id,
            host: v.host,
            remote_path: v.remote_path,
            local_path: v.local_path,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SaveRemotePathMappingBody {
    pub host: String,
    pub remote_path: String,
    pub local_path: String,
}

#[utoipa::path(
    get,
    path = "/downloads/clients",
    tag = "Downloads",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "List download clients", body = [DownloadClientResponse]),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn list_download_clients(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(principal): RequireSystemSettings,
) -> Result<Json<Vec<DownloadClientResponse>>, ApiError> {
    state
        .check_interactive_rate_limit("downloads.clients.list", principal.user_id)
        .await?;
    let rows = state.runtime.acquisition.list_download_clients().await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/downloads/clients",
    tag = "Downloads",
    request_body = SaveDownloadClientBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Download client created", body = DownloadClientResponse),
        (status = 400, description = "Invalid request", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn create_download_client(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<SaveDownloadClientBody>,
) -> Result<(StatusCode, Json<DownloadClientResponse>), ApiError> {
    state
        .check_interactive_rate_limit("downloads.clients.create", principal.user_id)
        .await?;
    validate_vec_bound("tag_ids", body.tag_ids.len(), MAX_TAG_IDS)?;
    let saved = state
        .runtime
        .acquisition
        .create_download_client(body.into())
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.download_client_created",
            None,
            &ctx,
            json!({
                "id": saved.id.as_i64(),
                "name": saved.name,
                "client_type": saved.client_type,
                "base_url": redact_url_secrets(&saved.base_url),
            }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(saved.into())))
}

#[utoipa::path(
    get,
    path = "/downloads/clients/{id}",
    tag = "Downloads",
    params(("id" = DownloadClientId, Path, description = "Download client ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Download client detail", body = DownloadClientResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn get_download_client(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
) -> Result<Json<DownloadClientResponse>, ApiError> {
    state
        .check_interactive_rate_limit("downloads.clients.read", principal.user_id)
        .await?;
    let row = state
        .runtime
        .acquisition
        .get_download_client(DownloadClientId::new(id))
        .await?;
    Ok(Json(row.into()))
}

#[utoipa::path(
    patch,
    path = "/downloads/clients/{id}",
    tag = "Downloads",
    params(("id" = DownloadClientId, Path, description = "Download client ID")),
    request_body = SaveDownloadClientBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Download client updated", body = DownloadClientResponse),
        (status = 400, description = "Invalid request", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn update_download_client(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<SaveDownloadClientBody>,
) -> Result<Json<DownloadClientResponse>, ApiError> {
    state
        .check_interactive_rate_limit("downloads.clients.update", principal.user_id)
        .await?;
    validate_vec_bound("tag_ids", body.tag_ids.len(), MAX_TAG_IDS)?;
    let updated = state
        .runtime
        .acquisition
        .update_download_client(DownloadClientId::new(id), body.into())
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.download_client_updated",
            None,
            &ctx,
            json!({
                "id": updated.id.as_i64(),
                "name": updated.name,
                "client_type": updated.client_type,
                "base_url": redact_url_secrets(&updated.base_url),
                "enabled": updated.enabled,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/downloads/clients/{id}",
    tag = "Downloads",
    params(("id" = DownloadClientId, Path, description = "Download client ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Download client deleted"),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn delete_download_client(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state
        .check_interactive_rate_limit("downloads.clients.delete", principal.user_id)
        .await?;
    state
        .runtime
        .acquisition
        .delete_download_client(DownloadClientId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.download_client_deleted",
            None,
            &ctx,
            json!({ "id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/downloads/clients/{id}/test",
    tag = "Downloads",
    params(("id" = DownloadClientId, Path, description = "Download client ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Download client test result", body = ClientTestResult),
        (status = 400, description = "Test failed", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn test_download_client(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
) -> Result<Json<ClientTestResult>, ApiError> {
    state
        .check_ops_rate_limit("downloads.clients.test", principal.user_id)
        .await?;
    let res = state
        .runtime
        .acquisition
        .test_download_client(DownloadClientId::new(id))
        .await?;
    Ok(Json(res))
}

#[utoipa::path(
    post,
    path = "/downloads/clients/test",
    tag = "Downloads",
    request_body = TestDownloadClientConfigBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Unsaved download client test result", body = ClientTestResult),
        (status = 400, description = "Invalid request or test failed", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Referenced client not found", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn test_download_client_config(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<TestDownloadClientConfigBody>,
) -> Result<Json<ClientTestResult>, ApiError> {
    state
        .check_ops_rate_limit("downloads.clients.test_config", principal.user_id)
        .await?;
    let res = state
        .runtime
        .acquisition
        .test_download_client_config(
            body.id,
            body.client_type,
            &body.base_url,
            body.username,
            body.secret.map(|s| s.expose_secret().to_string()),
            body.ignore_tls_errors,
            body.seed_relocate_path,
        )
        .await?;
    Ok(Json(res))
}

#[utoipa::path(
    get,
    path = "/downloads/mappings",
    tag = "Downloads",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "List remote path mappings", body = [RemotePathMappingResponse]),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn list_mappings(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(principal): RequireSystemSettings,
) -> Result<Json<Vec<RemotePathMappingResponse>>, ApiError> {
    state
        .check_interactive_rate_limit("downloads.mappings.list", principal.user_id)
        .await?;
    let rows = state.runtime.acquisition.list_remote_path_mappings().await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/downloads/mappings",
    tag = "Downloads",
    request_body = SaveRemotePathMappingBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Remote path mapping created", body = RemotePathMappingResponse),
        (status = 400, description = "Invalid request", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn create_mapping(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<SaveRemotePathMappingBody>,
) -> Result<(StatusCode, Json<RemotePathMappingResponse>), ApiError> {
    state
        .check_interactive_rate_limit("downloads.mappings.create", principal.user_id)
        .await?;
    let saved = state
        .runtime
        .acquisition
        .create_remote_path_mapping(SaveRemotePathMappingInput {
            host: body.host,
            remote_path: body.remote_path,
            local_path: body.local_path,
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.remote_path_mapping_created",
            None,
            &ctx,
            json!({
                "id": saved.id.as_i64(),
                "host": saved.host,
                "remote_path": saved.remote_path,
                "local_path": saved.local_path,
            }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(saved.into())))
}

#[utoipa::path(
    patch,
    path = "/downloads/mappings/{id}",
    tag = "Downloads",
    params(("id" = RemotePathMappingId, Path, description = "Remote path mapping ID")),
    request_body = SaveRemotePathMappingBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Remote path mapping updated", body = RemotePathMappingResponse),
        (status = 400, description = "Invalid request", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn update_mapping(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<SaveRemotePathMappingBody>,
) -> Result<Json<RemotePathMappingResponse>, ApiError> {
    state
        .check_interactive_rate_limit("downloads.mappings.update", principal.user_id)
        .await?;
    let updated = state
        .runtime
        .acquisition
        .update_remote_path_mapping(
            RemotePathMappingId::new(id),
            SaveRemotePathMappingInput {
                host: body.host,
                remote_path: body.remote_path,
                local_path: body.local_path,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.remote_path_mapping_updated",
            None,
            &ctx,
            json!({
                "id": updated.id.as_i64(),
                "host": updated.host,
                "remote_path": updated.remote_path,
                "local_path": updated.local_path,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/downloads/mappings/{id}",
    tag = "Downloads",
    params(("id" = RemotePathMappingId, Path, description = "Remote path mapping ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Remote path mapping deleted"),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn delete_mapping(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state
        .check_interactive_rate_limit("downloads.mappings.delete", principal.user_id)
        .await?;
    state
        .runtime
        .acquisition
        .delete_remote_path_mapping(RemotePathMappingId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.remote_path_mapping_deleted",
            None,
            &ctx,
            json!({ "id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_download_clients, create_download_client))
        .routes(routes!(test_download_client_config))
        .routes(routes!(
            get_download_client,
            update_download_client,
            delete_download_client
        ))
        .routes(routes!(test_download_client))
        .routes(routes!(list_mappings, create_mapping))
        .routes(routes!(update_mapping, delete_mapping))
}
