//! Quality profile CRUD, simple-mode catalog, and clone-to-advanced HTTP routes (`/quality/profiles/*`, `/quality/simple-catalog`).
//!
//! Owns profile DTOs and delegates Simple/Advanced profile persistence and cloning to `marquee-core::quality`.
//! Invariants: read endpoints and catalog lookup require pre-path `RequireLibraryView`; mutations
//! require pre-path/pre-body `RequireSystemSettings`, rate limits, `JsonObject`, and audit logging.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{QualityProfileView, SaveQualityProfileInput};
use marquee_domain::quality::simple::{SimpleCatalog, simple_catalog};
use marquee_domain::quality::{QualityTierConfig, SimpleProfileConfig};
use marquee_domain::{CustomFormatId, ProfileMode, QualityProfileId, VirtualMediaType};

use super::{MAX_FORMAT_SCORES, MAX_QUALITIES, default_true, validate_vec_bound};
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::{JsonObject, parse_optional_json_object};
use crate::middleware::{RequireLibraryView, RequireSystemSettings, ServerState};
use crate::proxy::RequestContext;

fn default_vmt() -> VirtualMediaType {
    VirtualMediaType::Any
}

fn default_profile_mode() -> ProfileMode {
    ProfileMode::Advanced
}

fn default_one() -> i32 {
    1
}

fn default_profile_language() -> String {
    "any".to_string()
}

#[derive(Debug, Serialize, ToSchema)]
pub struct QualityProfileResponse {
    pub id: QualityProfileId,
    pub name: String,
    pub default_label: Option<String>,
    pub media_type: VirtualMediaType,
    pub language: String,
    pub mode: ProfileMode,
    pub upgrade_allowed: bool,
    pub cutoff_quality: String,
    pub min_format_score: i32,
    pub cutoff_format_score: i32,
    pub min_upgrade_increment: i32,
    pub qualities: Vec<QualityTierConfig>,
    pub format_scores: BTreeMap<String, i32>,
    pub simple_config: Option<SimpleProfileConfig>,
    pub source: String,
    pub external_id: Option<String>,
    pub external_slug: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<QualityProfileView> for QualityProfileResponse {
    fn from(v: QualityProfileView) -> Self {
        Self {
            id: v.id,
            name: v.name,
            default_label: v.default_label,
            media_type: v.media_type,
            language: v.language,
            mode: v.mode,
            upgrade_allowed: v.upgrade_allowed,
            cutoff_quality: v.cutoff_quality,
            min_format_score: v.min_format_score,
            cutoff_format_score: v.cutoff_format_score,
            min_upgrade_increment: v.min_upgrade_increment,
            qualities: v.qualities,
            format_scores: v
                .format_scores
                .into_iter()
                .map(|(k, val)| (k.to_string(), val))
                .collect(),
            simple_config: v.simple_config,
            source: v.source,
            external_id: v.external_id,
            external_slug: v.external_slug,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

fn deserialize_double_option<'de, T, D>(de: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::<T>::deserialize(de)?))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SaveQualityProfileBody {
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub default_label: Option<Option<String>>,
    #[serde(default = "default_vmt")]
    pub media_type: VirtualMediaType,
    #[serde(default = "default_profile_language")]
    pub language: String,
    #[serde(default = "default_profile_mode")]
    pub mode: ProfileMode,
    #[serde(default = "default_true")]
    pub upgrade_allowed: bool,
    pub cutoff_quality: String,
    #[serde(default)]
    pub min_format_score: i32,
    #[serde(default)]
    pub cutoff_format_score: i32,
    #[serde(default = "default_one")]
    pub min_upgrade_increment: i32,
    #[serde(default)]
    pub qualities: Vec<QualityTierConfig>,
    #[serde(default)]
    pub format_scores: BTreeMap<String, i32>,
    pub simple_config: Option<SimpleProfileConfig>,
}

#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct CloneAdvancedBody {
    #[serde(default)]
    pub name: Option<String>,
}

fn parse_format_scores(
    raw: BTreeMap<String, i32>,
) -> Result<BTreeMap<CustomFormatId, i32>, ApiError> {
    validate_vec_bound("format_scores", raw.len(), MAX_FORMAT_SCORES)?;
    let mut out = BTreeMap::new();
    for (k, v) in raw {
        let id = k
            .parse::<CustomFormatId>()
            .map_err(|_| ApiError::BadRequest(format!("Invalid custom format ID '{k}'")))?;
        out.insert(id, v);
    }
    Ok(out)
}

#[utoipa::path(
    get,
    path = "/quality/profiles",
    tag = "Quality",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "List quality profiles", body = [QualityProfileResponse]),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn list_profiles(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(_principal): RequireLibraryView,
) -> Result<Json<Vec<QualityProfileResponse>>, ApiError> {
    let rows = state.runtime.quality.list_profiles().await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/quality/profiles",
    tag = "Quality",
    request_body = SaveQualityProfileBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Quality profile created", body = QualityProfileResponse),
        (status = 400, description = "Invalid quality profile payload", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn create_profile(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<SaveQualityProfileBody>,
) -> Result<(StatusCode, Json<QualityProfileResponse>), ApiError> {
    state
        .check_interactive_rate_limit("quality.profile_create", principal.user_id)
        .await?;
    validate_vec_bound("qualities", body.qualities.len(), MAX_QUALITIES)?;
    let format_scores = parse_format_scores(body.format_scores)?;
    let saved = state
        .runtime
        .quality
        .create_profile(SaveQualityProfileInput {
            name: body.name,
            default_label: body.default_label.flatten(),
            media_type: body.media_type,
            language: body.language,
            mode: body.mode,
            upgrade_allowed: body.upgrade_allowed,
            cutoff_quality: body.cutoff_quality,
            min_format_score: body.min_format_score,
            cutoff_format_score: body.cutoff_format_score,
            min_upgrade_increment: body.min_upgrade_increment,
            qualities: body.qualities,
            format_scores,
            simple_config: body.simple_config,
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "quality.profile_created",
            None,
            &ctx,
            json!({
                "profile_id": saved.id.as_i64(),
                "name": saved.name,
                "mode": format!("{:?}", saved.mode),
            }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(saved.into())))
}

#[utoipa::path(
    get,
    path = "/quality/profiles/{id}",
    tag = "Quality",
    params(("id" = QualityProfileId, Path, description = "Quality profile ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Quality profile detail", body = QualityProfileResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn get_profile(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(_principal): RequireLibraryView,
    Path(id): Path<i64>,
) -> Result<Json<QualityProfileResponse>, ApiError> {
    let p = state
        .runtime
        .quality
        .get_profile(QualityProfileId::new(id))
        .await?;
    Ok(Json(p.into()))
}

#[utoipa::path(
    patch,
    path = "/quality/profiles/{id}",
    tag = "Quality",
    params(("id" = QualityProfileId, Path, description = "Quality profile ID")),
    request_body = SaveQualityProfileBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Quality profile updated", body = QualityProfileResponse),
        (status = 400, description = "Invalid quality profile payload", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn update_profile(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<SaveQualityProfileBody>,
) -> Result<Json<QualityProfileResponse>, ApiError> {
    state
        .check_interactive_rate_limit("quality.profile_update", principal.user_id)
        .await?;
    validate_vec_bound("qualities", body.qualities.len(), MAX_QUALITIES)?;
    let format_scores = parse_format_scores(body.format_scores)?;
    let label_patch = body.default_label;
    let updated = state
        .runtime
        .quality
        .update_profile_with_label_patch(
            QualityProfileId::new(id),
            SaveQualityProfileInput {
                name: body.name,
                default_label: label_patch.clone().flatten(),
                media_type: body.media_type,
                language: body.language,
                mode: body.mode,
                upgrade_allowed: body.upgrade_allowed,
                cutoff_quality: body.cutoff_quality,
                min_format_score: body.min_format_score,
                cutoff_format_score: body.cutoff_format_score,
                min_upgrade_increment: body.min_upgrade_increment,
                qualities: body.qualities,
                format_scores,
                simple_config: body.simple_config,
            },
            label_patch,
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "quality.profile_updated",
            None,
            &ctx,
            json!({
                "profile_id": updated.id.as_i64(),
                "name": updated.name,
                "mode": format!("{:?}", updated.mode),
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/quality/profiles/{id}",
    tag = "Quality",
    params(("id" = QualityProfileId, Path, description = "Quality profile ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Quality profile deleted"),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn delete_profile(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state
        .check_interactive_rate_limit("quality.profile_delete", principal.user_id)
        .await?;
    state
        .runtime
        .quality
        .delete_profile(QualityProfileId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "quality.profile_deleted",
            None,
            &ctx,
            json!({ "profile_id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    get,
    path = "/quality/simple-catalog",
    tag = "Quality",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Embedded Simple Lifecycle Mode catalog (stages, presets, size strategies)", body = SimpleCatalog),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn get_simple_catalog(
    RequireLibraryView(_principal): RequireLibraryView,
) -> Result<Json<SimpleCatalog>, ApiError> {
    Ok(Json(simple_catalog().clone()))
}

#[utoipa::path(
    post,
    path = "/quality/profiles/{id}/clone-advanced",
    tag = "Quality",
    params(("id" = QualityProfileId, Path, description = "Simple quality profile ID to clone into Advanced Mode")),
    request_body(content = Option<CloneAdvancedBody>, description = "Optional custom name for the cloned Advanced profile"),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Cloned Advanced profile created with translated Custom Formats", body = QualityProfileResponse),
        (status = 400, description = "Invalid clone payload", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn clone_profile_to_advanced(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
    body: Bytes,
) -> Result<(StatusCode, Json<QualityProfileResponse>), ApiError> {
    state
        .check_interactive_rate_limit("quality.profile_clone", principal.user_id)
        .await?;
    let parsed: CloneAdvancedBody = parse_optional_json_object(&body)?;
    let cloned = state
        .runtime
        .quality
        .clone_simple_to_advanced(QualityProfileId::new(id), parsed.name)
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "quality.profile_cloned_to_advanced",
            None,
            &ctx,
            json!({
                "source_profile_id": id,
                "cloned_profile_id": cloned.id.as_i64(),
                "name": cloned.name,
            }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(cloned.into())))
}

#[utoipa::path(
    post,
    path = "/quality/profiles/seed-anime",
    tag = "Quality",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Recommended Anime Simple profiles seeded (idempotent) and returned", body = [QualityProfileResponse]),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn seed_anime_profiles(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
) -> Result<Json<Vec<QualityProfileResponse>>, ApiError> {
    state
        .check_interactive_rate_limit("quality.seed_anime", principal.user_id)
        .await?;
    marquee_core::seed_recommended_anime_profiles(&state.runtime.db)
        .await
        .map_err(ApiError::from)?;
    let rows: Vec<QualityProfileResponse> = state
        .runtime
        .quality
        .list_profiles()
        .await?
        .into_iter()
        .filter(|p| p.media_type == VirtualMediaType::Anime)
        .map(Into::into)
        .collect();
    state
        .record_audit(
            Some(principal.user_id),
            "quality.anime_profiles_seeded",
            None,
            &ctx,
            json!({ "anime_profile_count": rows.len() }),
        )
        .await;
    Ok(Json(rows))
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(get_simple_catalog))
        .routes(routes!(seed_anime_profiles))
        .routes(routes!(list_profiles, create_profile))
        .routes(routes!(get_profile, update_profile, delete_profile))
        .routes(routes!(clone_profile_to_advanced))
}
