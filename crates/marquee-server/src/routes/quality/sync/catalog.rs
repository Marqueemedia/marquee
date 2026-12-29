//! TRaSH Guides / Profilarr catalog browse, selective import, and direct-paste import HTTP routes.
//!
//! Owns DTOs and bounded payload checks for `/quality/catalog`, `/quality/catalog/import`, and
//! `/quality/import`, delegating upstream fetches and transactional apply to `marquee-core::quality`.
//! Invariants: requires pre-body `RequireSystemSettings`, ops rate limits, 256 KiB raw payload cap,
//! and audit records on imports.

use std::sync::Arc;

use axum::{Extension, Json, extract::State};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::CatalogProfileEntryView;

use super::super::{MAX_SELECTED_URLS, validate_vec_bound};
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{RequireSystemSettings, ServerState};
use crate::proxy::RequestContext;

const MAX_RAW_IMPORT_PAYLOAD_BYTES: usize = 256 * 1024;

fn default_any_mt() -> String {
    "any".to_string()
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct DirectImportBody {
    /// `"profilarr"` or `"trash"`
    pub kind: String,
    #[serde(default = "default_any_mt")]
    pub media_type: String,
    pub payload: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CatalogQueryBody {
    /// `"profilarr"` or `"trash"`
    pub kind: String,
    pub repo_url: String,
    pub branch: String,
    pub media_type: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CatalogProfileEntryResponse {
    pub name: String,
    pub slug: String,
    pub download_url: String,
    pub kind: String,
    pub media_type: String,
    pub already_imported: bool,
}

impl From<CatalogProfileEntryView> for CatalogProfileEntryResponse {
    fn from(v: CatalogProfileEntryView) -> Self {
        Self {
            name: v.name,
            slug: v.slug,
            download_url: v.download_url,
            kind: v.kind,
            media_type: v.media_type,
            already_imported: v.already_imported,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CatalogImportBody {
    /// `"profilarr"` or `"trash"`
    pub kind: String,
    pub repo_url: String,
    pub branch: String,
    pub media_type: String,
    pub selected_urls: Vec<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CatalogImportResponse {
    pub kind: String,
    pub formats_synced: usize,
    pub profiles_synced: usize,
    pub warnings: Vec<String>,
}

#[utoipa::path(
    post,
    path = "/quality/import",
    tag = "Quality",
    request_body = DirectImportBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Direct paste import summary", body = CatalogImportResponse),
        (status = 400, description = "Invalid import payload", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn import_raw_payload(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<DirectImportBody>,
) -> Result<Json<CatalogImportResponse>, ApiError> {
    state
        .check_ops_rate_limit("quality.raw_import", principal.user_id)
        .await?;
    if body.payload.len() > MAX_RAW_IMPORT_PAYLOAD_BYTES {
        return Err(ApiError::validation(
            "payload",
            "Import payload must not exceed 256 KiB",
        ));
    }
    let summary = state
        .runtime
        .quality
        .import_raw_payload(&body.kind, &body.media_type, &body.payload)
        .await?;
    let kind = body.kind.trim().to_ascii_lowercase();
    state
        .record_audit(
            Some(principal.user_id),
            "quality.raw_payload_imported",
            None,
            &ctx,
            json!({
                "kind": kind,
                "media_type": body.media_type,
                "formats_synced": summary.custom_formats_upserted,
                "profiles_synced": summary.profiles_upserted,
            }),
        )
        .await;
    Ok(Json(CatalogImportResponse {
        kind,
        formats_synced: summary.custom_formats_upserted,
        profiles_synced: summary.profiles_upserted,
        warnings: summary.warnings,
    }))
}

#[utoipa::path(
    post,
    path = "/quality/catalog",
    tag = "Quality",
    request_body = CatalogQueryBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Available profiles from a TRaSH Guides or Profilarr repository", body = [CatalogProfileEntryResponse]),
        (status = 400, description = "Invalid catalog query parameters", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope),
        (status = 503, description = "Upstream catalog unavailable", body = ErrorEnvelope)
    )
)]
async fn list_catalog(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<CatalogQueryBody>,
) -> Result<Json<Vec<CatalogProfileEntryResponse>>, ApiError> {
    state
        .check_ops_rate_limit("quality.catalog_list", principal.user_id)
        .await?;
    let entries = state
        .runtime
        .quality
        .list_sync_catalog_profiles(&body.kind, &body.repo_url, &body.branch, &body.media_type)
        .await?;
    Ok(Json(entries.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/quality/catalog/import",
    tag = "Quality",
    request_body = CatalogImportBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Selective import summary for TRaSH Guides / Profilarr profiles", body = CatalogImportResponse),
        (status = 400, description = "Invalid catalog import request", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope),
        (status = 503, description = "Upstream catalog unavailable", body = ErrorEnvelope)
    )
)]
async fn import_catalog(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<CatalogImportBody>,
) -> Result<Json<CatalogImportResponse>, ApiError> {
    state
        .check_ops_rate_limit("quality.catalog_import", principal.user_id)
        .await?;
    validate_vec_bound("selected_urls", body.selected_urls.len(), MAX_SELECTED_URLS)?;
    let summary = state
        .runtime
        .quality
        .import_sync_catalog_profiles(
            &body.kind,
            &body.repo_url,
            &body.branch,
            &body.media_type,
            &body.selected_urls,
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "quality.catalog_imported",
            None,
            &ctx,
            json!({
                "kind": summary.kind,
                "repo_url": body.repo_url.trim(),
                "selected_count": body.selected_urls.len(),
                "formats_synced": summary.formats_synced,
                "profiles_synced": summary.profiles_synced,
            }),
        )
        .await;
    Ok(Json(CatalogImportResponse {
        kind: summary.kind,
        formats_synced: summary.formats_synced,
        profiles_synced: summary.profiles_synced,
        warnings: summary.warnings,
    }))
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_catalog))
        .routes(routes!(import_catalog))
        .routes(routes!(import_raw_payload))
}
