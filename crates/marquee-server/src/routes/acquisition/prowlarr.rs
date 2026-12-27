//! Prowlarr sync configuration, connectivity test, and manual sync HTTP routes (`/indexers/prowlarr/*`).
//!
//! Delegates config persistence, connection tests, and deduplicated background sync jobs to
//! `marquee-core::acquisition` and `marquee-core::jobs`.
//! Invariants: all endpoints enforce `RequireSystemSettings` pre-body, use `JsonObject` for JSON
//! payloads, keep API keys in `SecretString`, and redact URLs and secrets in logs/audits.

use std::fmt;
use std::sync::Arc;

use axum::{Extension, Json, extract::State, http::StatusCode};
use chrono::{DateTime, Utc};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::jobs::DEDUP_PROWLARR_SYNC;
use marquee_core::{
    EnqueueJobRequest, ProwlarrConfigView, ProwlarrTestResult, SaveProwlarrConfigInput,
};
use marquee_domain::QueueClass;
use marquee_integrations::http::redact_url_secrets;

use super::default_true;
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{RequireSystemSettings, ServerState};
use crate::proxy::RequestContext;
use crate::routes::jobs::AsyncJobAcceptedResponse;

#[derive(Debug, Serialize, ToSchema)]
pub struct ProwlarrConfigResponse {
    pub base_url: String,
    pub has_api_key: bool,
    pub sync_indexers: bool,
    pub sync_download_clients: bool,
    pub tag_filter: String,
    pub last_synced_at: Option<DateTime<Utc>>,
}

impl From<ProwlarrConfigView> for ProwlarrConfigResponse {
    fn from(v: ProwlarrConfigView) -> Self {
        Self {
            base_url: v.base_url,
            has_api_key: v.has_api_key,
            sync_indexers: v.sync_indexers,
            sync_download_clients: v.sync_download_clients,
            tag_filter: v.tag_filter,
            last_synced_at: v.last_synced_at,
        }
    }
}

#[derive(Deserialize, ToSchema)]
pub struct SaveProwlarrConfigBody {
    pub base_url: String,
    #[schema(value_type = Option<String>)]
    pub api_key: Option<SecretString>,
    #[serde(default = "default_true")]
    pub sync_indexers: bool,
    #[serde(default)]
    pub sync_download_clients: bool,
    #[serde(default)]
    pub tag_filter: String,
}

impl fmt::Debug for SaveProwlarrConfigBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SaveProwlarrConfigBody")
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("sync_indexers", &self.sync_indexers)
            .field("sync_download_clients", &self.sync_download_clients)
            .field("tag_filter", &self.tag_filter)
            .finish()
    }
}

#[derive(Deserialize, ToSchema)]
pub struct ProwlarrActionBody {
    pub base_url: Option<String>,
    #[schema(value_type = Option<String>)]
    pub api_key: Option<SecretString>,
    pub sync_indexers: Option<bool>,
    pub sync_download_clients: Option<bool>,
}

impl fmt::Debug for ProwlarrActionBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProwlarrActionBody")
            .field(
                "base_url",
                &self.base_url.as_deref().map(redact_url_secrets),
            )
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("sync_indexers", &self.sync_indexers)
            .field("sync_download_clients", &self.sync_download_clients)
            .finish()
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ProwlarrTestResponse {
    pub ok: bool,
    pub app_name: Option<String>,
    pub version: Option<String>,
    pub indexer_count: usize,
    pub download_client_count: usize,
}

impl From<ProwlarrTestResult> for ProwlarrTestResponse {
    fn from(v: ProwlarrTestResult) -> Self {
        Self {
            ok: v.ok,
            app_name: v.app_name,
            version: v.version,
            indexer_count: v.indexer_count,
            download_client_count: v.download_client_count,
        }
    }
}

#[utoipa::path(
    get,
    path = "/indexers/prowlarr",
    tag = "Indexers",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Prowlarr sync configuration", body = ProwlarrConfigResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn get_prowlarr_config(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(principal): RequireSystemSettings,
) -> Result<Json<ProwlarrConfigResponse>, ApiError> {
    state
        .check_interactive_rate_limit("prowlarr.config.read", principal.user_id)
        .await?;
    let cfg = state.runtime.acquisition.get_prowlarr_config().await?;
    Ok(Json(cfg.into()))
}

#[utoipa::path(
    put,
    path = "/indexers/prowlarr",
    tag = "Indexers",
    request_body = SaveProwlarrConfigBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Updated Prowlarr sync configuration", body = ProwlarrConfigResponse),
        (status = 400, description = "Invalid configuration", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn save_prowlarr_config(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<SaveProwlarrConfigBody>,
) -> Result<Json<ProwlarrConfigResponse>, ApiError> {
    state
        .check_interactive_rate_limit("prowlarr.config.save", principal.user_id)
        .await?;
    let api_key_updated = body.api_key.is_some();
    let cfg = state
        .runtime
        .acquisition
        .save_prowlarr_config(SaveProwlarrConfigInput {
            base_url: body.base_url,
            api_key: body.api_key,
            sync_indexers: body.sync_indexers,
            sync_download_clients: body.sync_download_clients,
            tag_filter: body.tag_filter,
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.prowlarr_updated",
            None,
            &ctx,
            json!({
                "base_url": redact_url_secrets(&cfg.base_url),
                "api_key_updated": api_key_updated,
                "sync_indexers": cfg.sync_indexers,
                "sync_download_clients": cfg.sync_download_clients,
            }),
        )
        .await;
    Ok(Json(cfg.into()))
}

#[utoipa::path(
    post,
    path = "/indexers/prowlarr/test",
    tag = "Indexers",
    request_body = ProwlarrActionBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Prowlarr connection test result", body = ProwlarrTestResponse),
        (status = 400, description = "Connection test failed or invalid request", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn test_prowlarr(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<ProwlarrActionBody>,
) -> Result<Json<ProwlarrTestResponse>, ApiError> {
    state
        .check_ops_rate_limit("prowlarr.test", principal.user_id)
        .await?;
    let res = state
        .runtime
        .acquisition
        .test_prowlarr_connection(body.base_url.as_deref(), body.api_key.as_ref())
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    post,
    path = "/indexers/prowlarr/sync",
    tag = "Indexers",
    request_body = ProwlarrActionBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 202, description = "Prowlarr sync job queued (uses saved Prowlarr credentials)", body = AsyncJobAcceptedResponse),
        (status = 400, description = "Invalid sync request", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn sync_prowlarr(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<ProwlarrActionBody>,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    state
        .check_ops_rate_limit("prowlarr.sync", principal.user_id)
        .await?;
    if body.base_url.as_deref().is_some_and(|u| !u.trim().is_empty()) {
        return Err(ApiError::validation(
            "base_url",
            "Save Prowlarr settings before syncing; ad-hoc base_url overrides are not accepted on sync",
        ));
    }
    if body
        .api_key
        .as_ref()
        .is_some_and(|k| !k.expose_secret().trim().is_empty())
    {
        return Err(ApiError::validation(
            "api_key",
            "Save Prowlarr settings before syncing; ad-hoc api_key overrides are not accepted on sync",
        ));
    }
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: marquee_core::JOB_PROWLARR_SYNC.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some(DEDUP_PROWLARR_SYNC.to_string()),
            priority: 10,
            payload: json!({
                "sync_indexers": body.sync_indexers,
                "sync_download_clients": body.sync_download_clients,
            }),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.prowlarr_sync_triggered",
            None,
            &ctx,
            json!({
                "job_id": enqueued.job_id.as_i64(),
                "sync_indexers": body.sync_indexers,
                "sync_download_clients": body.sync_download_clients,
            }),
        )
        .await;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(get_prowlarr_config, save_prowlarr_config))
        .routes(routes!(test_prowlarr))
        .routes(routes!(sync_prowlarr))
}
