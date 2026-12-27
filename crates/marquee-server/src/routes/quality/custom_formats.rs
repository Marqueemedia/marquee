//! Custom format CRUD HTTP routes (`/quality/formats/*`).
//!
//! Owns custom format request/response DTOs and specification bounds while delegating persistence
//! and validation to `marquee-core::quality`.
//! Invariants: read endpoints require pre-path `RequireLibraryView`; mutations require
//! pre-path/pre-body `RequireSystemSettings`, rate limits, `JsonObject`, and audit logging.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{CustomFormatView, SaveCustomFormatInput};
use marquee_domain::CustomFormatId;
use marquee_domain::quality::{FormatCondition, compiled::CompileWarning};

use super::{MAX_CONDITIONS, validate_vec_bound};
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{RequireLibraryView, RequireSystemSettings, ServerState};
use crate::proxy::RequestContext;

#[derive(Debug, Serialize, ToSchema)]
pub struct CustomFormatResponse {
    pub id: CustomFormatId,
    pub name: String,
    pub description: Option<String>,
    pub category: String,
    pub include_when_renaming: bool,
    pub conditions: Vec<FormatCondition>,
    pub source: String,
    pub external_id: Option<String>,
    pub compile_warnings: Vec<CompileWarning>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<CustomFormatView> for CustomFormatResponse {
    fn from(v: CustomFormatView) -> Self {
        Self {
            id: v.id,
            name: v.name,
            description: v.description,
            category: v.category,
            include_when_renaming: v.include_when_renaming,
            conditions: v.conditions,
            source: v.source,
            external_id: v.external_id,
            compile_warnings: v.compile_warnings,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SaveCustomFormatBody {
    pub name: String,
    pub description: Option<String>,
    #[serde(default)]
    pub include_when_renaming: bool,
    #[serde(default)]
    pub conditions: Vec<FormatCondition>,
}

#[utoipa::path(
    get,
    path = "/quality/formats",
    tag = "Quality",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "List custom formats", body = [CustomFormatResponse]),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn list_custom_formats(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(_principal): RequireLibraryView,
) -> Result<Json<Vec<CustomFormatResponse>>, ApiError> {
    let rows = state.runtime.quality.list_custom_formats().await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/quality/formats",
    tag = "Quality",
    request_body = SaveCustomFormatBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Custom format created", body = CustomFormatResponse),
        (status = 400, description = "Invalid custom format payload", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn create_custom_format(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<SaveCustomFormatBody>,
) -> Result<(StatusCode, Json<CustomFormatResponse>), ApiError> {
    state
        .check_interactive_rate_limit("quality.custom_format_create", principal.user_id)
        .await?;
    validate_vec_bound("conditions", body.conditions.len(), MAX_CONDITIONS)?;
    let saved = state
        .runtime
        .quality
        .create_custom_format(SaveCustomFormatInput {
            name: body.name,
            description: body.description,
            include_when_renaming: body.include_when_renaming,
            conditions: body.conditions,
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "quality.custom_format_created",
            None,
            &ctx,
            json!({
                "custom_format_id": saved.id.as_i64(),
                "name": saved.name,
            }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(saved.into())))
}

#[utoipa::path(
    get,
    path = "/quality/formats/{id}",
    tag = "Quality",
    params(("id" = CustomFormatId, Path, description = "Custom format ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Custom format detail", body = CustomFormatResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn get_custom_format(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(_principal): RequireLibraryView,
    Path(id): Path<i64>,
) -> Result<Json<CustomFormatResponse>, ApiError> {
    let cf = state
        .runtime
        .quality
        .get_custom_format(CustomFormatId::new(id))
        .await?;
    Ok(Json(cf.into()))
}

#[utoipa::path(
    patch,
    path = "/quality/formats/{id}",
    tag = "Quality",
    params(("id" = CustomFormatId, Path, description = "Custom format ID")),
    request_body = SaveCustomFormatBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Custom format updated", body = CustomFormatResponse),
        (status = 400, description = "Invalid custom format payload", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn update_custom_format(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<SaveCustomFormatBody>,
) -> Result<Json<CustomFormatResponse>, ApiError> {
    state
        .check_interactive_rate_limit("quality.custom_format_update", principal.user_id)
        .await?;
    validate_vec_bound("conditions", body.conditions.len(), MAX_CONDITIONS)?;
    let updated = state
        .runtime
        .quality
        .update_custom_format(
            CustomFormatId::new(id),
            SaveCustomFormatInput {
                name: body.name,
                description: body.description,
                include_when_renaming: body.include_when_renaming,
                conditions: body.conditions,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "quality.custom_format_updated",
            None,
            &ctx,
            json!({
                "custom_format_id": updated.id.as_i64(),
                "name": updated.name,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/quality/formats/{id}",
    tag = "Quality",
    params(("id" = CustomFormatId, Path, description = "Custom format ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Custom format deleted"),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn delete_custom_format(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state
        .check_interactive_rate_limit("quality.custom_format_delete", principal.user_id)
        .await?;
    state
        .runtime
        .quality
        .delete_custom_format(CustomFormatId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "quality.custom_format_deleted",
            None,
            &ctx,
            json!({ "custom_format_id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_custom_formats, create_custom_format))
        .routes(routes!(
            get_custom_format,
            update_custom_format,
            delete_custom_format
        ))
}
