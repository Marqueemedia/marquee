//! Quality tier catalog, anime presets, and size-limit definition HTTP routes (`/quality/tiers`, `/quality/definitions/*`).
//!
//! Delegates tier metadata, size-limit updates, and preset resets to `marquee-core::quality`.
//! Invariants: read endpoints require pre-path `RequireLibraryView`; updates and preset resets
//! require pre-path/pre-body `RequireSystemSettings`, rate limits, `JsonObject`, and audit logging.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{QualityDefinitionView, UpdateQualityDefinitionInput};
use marquee_domain::quality::{AnimeSimplePreset, CANONICAL_QUALITIES, anime_simple_presets};
use marquee_domain::QualityDefinitionId;

use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{RequireLibraryView, RequireSystemSettings, ServerState};
use crate::proxy::RequestContext;

const MAX_MB_PER_MIN: f64 = 10_000.0;

#[derive(Debug, Serialize, ToSchema)]
pub struct QualityDefinitionResponse {
    pub id: QualityDefinitionId,
    pub media_type: String,
    pub quality_name: String,
    pub title: String,
    pub min_mb_per_min: f64,
    pub max_mb_per_min: Option<f64>,
    pub preferred_mb_per_min: Option<f64>,
}

impl From<QualityDefinitionView> for QualityDefinitionResponse {
    fn from(v: QualityDefinitionView) -> Self {
        Self {
            id: v.id,
            media_type: v.media_type,
            quality_name: v.quality_name,
            title: v.title,
            min_mb_per_min: v.min_mb_per_min,
            max_mb_per_min: v.max_mb_per_min,
            preferred_mb_per_min: v.preferred_mb_per_min,
        }
    }
}

#[derive(Debug, Default, Deserialize, IntoParams, ToSchema)]
pub struct ListQualityDefinitionsQuery {
    /// Optional filter: `movie` or `series`.
    pub media_type: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateQualityDefinitionBody {
    pub title: Option<String>,
    pub min_mb_per_min: f64,
    pub max_mb_per_min: Option<f64>,
    pub preferred_mb_per_min: Option<f64>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ApplySizePresetBody {
    /// Preset name: `balanced`, `compact`, `relaxed`, or `trash`.
    pub preset: String,
    /// Optional media type scope (`movie` or `series`). Omit to apply to both.
    #[serde(default)]
    pub media_type: Option<String>,
}

fn validate_mb_per_min(field: &str, value: f64) -> Result<(), ApiError> {
    if !value.is_finite() || !(0.0..=MAX_MB_PER_MIN).contains(&value) {
        return Err(ApiError::validation(
            field,
            format!("{field} must be a finite number between 0 and {MAX_MB_PER_MIN}"),
        ));
    }
    Ok(())
}

#[utoipa::path(
    get,
    path = "/quality/tiers",
    tag = "Quality",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Canonical quality tiers ordered highest to lowest", body = [String]),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn list_canonical_tiers(
    RequireLibraryView(_principal): RequireLibraryView,
) -> Result<Json<Vec<String>>, ApiError> {
    Ok(Json(
        CANONICAL_QUALITIES.iter().map(|s| (*s).to_string()).collect(),
    ))
}

#[utoipa::path(
    get,
    path = "/quality/anime-presets",
    tag = "Quality",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Curated Anime Simple Lifecycle presets", body = [AnimeSimplePreset]),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn list_anime_presets(
    RequireLibraryView(_principal): RequireLibraryView,
) -> Result<Json<Vec<AnimeSimplePreset>>, ApiError> {
    Ok(Json(anime_simple_presets()))
}

#[utoipa::path(
    get,
    path = "/quality/definitions",
    tag = "Quality",
    params(ListQualityDefinitionsQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "List quality size definitions", body = [QualityDefinitionResponse]),
        (status = 400, description = "Invalid filter", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn list_definitions(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(_principal): RequireLibraryView,
    Query(query): Query<ListQualityDefinitionsQuery>,
) -> Result<Json<Vec<QualityDefinitionResponse>>, ApiError> {
    let defs = state
        .runtime
        .quality
        .list_quality_definitions_filtered(query.media_type.as_deref())
        .await?;
    Ok(Json(defs.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    patch,
    path = "/quality/definitions/{id}",
    tag = "Quality",
    params(("id" = QualityDefinitionId, Path, description = "Quality definition ID")),
    request_body = UpdateQualityDefinitionBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Quality definition updated", body = QualityDefinitionResponse),
        (status = 400, description = "Invalid size definition payload", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn update_definition(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<UpdateQualityDefinitionBody>,
) -> Result<Json<QualityDefinitionResponse>, ApiError> {
    state
        .check_interactive_rate_limit("quality.definition_update", principal.user_id)
        .await?;
    validate_mb_per_min("min_mb_per_min", body.min_mb_per_min)?;
    if let Some(max) = body.max_mb_per_min {
        validate_mb_per_min("max_mb_per_min", max)?;
    }
    if let Some(pref) = body.preferred_mb_per_min {
        validate_mb_per_min("preferred_mb_per_min", pref)?;
    }
    let updated = state
        .runtime
        .quality
        .update_quality_definition(
            QualityDefinitionId::new(id),
            UpdateQualityDefinitionInput {
                title: body.title,
                min_mb_per_min: body.min_mb_per_min,
                max_mb_per_min: body.max_mb_per_min,
                preferred_mb_per_min: body.preferred_mb_per_min,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "quality.definition_updated",
            None,
            &ctx,
            json!({
                "definition_id": updated.id.as_i64(),
                "media_type": updated.media_type,
                "quality_name": updated.quality_name,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    post,
    path = "/quality/definitions/preset",
    tag = "Quality",
    request_body = ApplySizePresetBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Size preset applied", body = [QualityDefinitionResponse]),
        (status = 400, description = "Invalid preset payload", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn apply_definition_preset(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<ApplySizePresetBody>,
) -> Result<Json<Vec<QualityDefinitionResponse>>, ApiError> {
    state
        .check_interactive_rate_limit("quality.definition_preset", principal.user_id)
        .await?;
    let defs = state
        .runtime
        .quality
        .apply_size_limit_preset_for_media_type(&body.preset, body.media_type.as_deref())
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "quality.definition_preset_applied",
            None,
            &ctx,
            json!({
                "preset": body.preset,
                "media_type": body.media_type,
                "count": defs.len(),
            }),
        )
        .await;
    Ok(Json(defs.into_iter().map(Into::into).collect()))
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_canonical_tiers))
        .routes(routes!(list_anime_presets))
        .routes(routes!(list_definitions))
        .routes(routes!(apply_definition_preset))
        .routes(routes!(update_definition))
}
