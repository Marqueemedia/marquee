//! Release profile (must-contain/must-not-contain/preferred terms) HTTP routes (`/quality/release-profiles/*`).
//!
//! Owns release profile DTOs and bounded term validation while delegating persistence to
//! `marquee-core::quality` and auditing all mutations.
//! Invariants: all endpoints require pre-path/pre-body `RequireSystemSettings`, rate limits on
//! mutations, and `JsonObject` validation.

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

use marquee_core::{ReleaseProfileView, SaveReleaseProfileInput};
use marquee_domain::quality::compiled::CompileWarning;
use marquee_domain::{IndexerId, ReleaseProfileId, RuleMediaScope, TagId};

use super::{MAX_RELEASE_TERMS, MAX_TAG_IDS, default_true, validate_vec_bound};
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{RequireSystemSettings, ServerState};
use crate::proxy::RequestContext;

#[derive(Debug, Serialize, ToSchema)]
pub struct ReleaseProfileResponse {
    pub id: ReleaseProfileId,
    pub name: String,
    pub enabled: bool,
    pub media_type: RuleMediaScope,
    pub required: Vec<String>,
    pub ignored: Vec<String>,
    pub indexer_id: Option<IndexerId>,
    pub tag_ids: Vec<TagId>,
    pub compile_warnings: Vec<CompileWarning>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<ReleaseProfileView> for ReleaseProfileResponse {
    fn from(v: ReleaseProfileView) -> Self {
        Self {
            id: v.id,
            name: v.name,
            enabled: v.enabled,
            media_type: v.media_type,
            required: v.required,
            ignored: v.ignored,
            indexer_id: v.indexer_id,
            tag_ids: v.tag_ids,
            compile_warnings: v.compile_warnings,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SaveReleaseProfileBody {
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub media_type: RuleMediaScope,
    #[serde(default)]
    pub required: Vec<String>,
    #[serde(default)]
    pub ignored: Vec<String>,
    pub indexer_id: Option<IndexerId>,
    #[serde(default)]
    pub tag_ids: Vec<TagId>,
}

#[utoipa::path(
    get,
    path = "/quality/release-profiles",
    tag = "Quality",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "List release profiles", body = [ReleaseProfileResponse]),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn list_release_profiles(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(_principal): RequireSystemSettings,
) -> Result<Json<Vec<ReleaseProfileResponse>>, ApiError> {
    let rows = state.runtime.quality.list_release_profiles().await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/quality/release-profiles",
    tag = "Quality",
    request_body = SaveReleaseProfileBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Release profile created", body = ReleaseProfileResponse),
        (status = 400, description = "Invalid release profile payload", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn create_release_profile(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<SaveReleaseProfileBody>,
) -> Result<(StatusCode, Json<ReleaseProfileResponse>), ApiError> {
    state
        .check_interactive_rate_limit("quality.release_profile_create", principal.user_id)
        .await?;
    validate_vec_bound("required", body.required.len(), MAX_RELEASE_TERMS)?;
    validate_vec_bound("ignored", body.ignored.len(), MAX_RELEASE_TERMS)?;
    validate_vec_bound("tag_ids", body.tag_ids.len(), MAX_TAG_IDS)?;
    let saved = state
        .runtime
        .quality
        .create_release_profile(SaveReleaseProfileInput {
            name: body.name,
            enabled: body.enabled,
            media_type: body.media_type,
            required: body.required,
            ignored: body.ignored,
            indexer_id: body.indexer_id,
            tag_ids: body.tag_ids,
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "quality.release_profile_created",
            None,
            &ctx,
            json!({
                "release_profile_id": saved.id.as_i64(),
                "name": saved.name,
            }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(saved.into())))
}

#[utoipa::path(
    get,
    path = "/quality/release-profiles/{id}",
    tag = "Quality",
    params(("id" = ReleaseProfileId, Path, description = "Release profile ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Release profile detail", body = ReleaseProfileResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn get_release_profile(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(_principal): RequireSystemSettings,
    Path(id): Path<i64>,
) -> Result<Json<ReleaseProfileResponse>, ApiError> {
    let rp = state
        .runtime
        .quality
        .get_release_profile(ReleaseProfileId::new(id))
        .await?;
    Ok(Json(rp.into()))
}

#[utoipa::path(
    patch,
    path = "/quality/release-profiles/{id}",
    tag = "Quality",
    params(("id" = ReleaseProfileId, Path, description = "Release profile ID")),
    request_body = SaveReleaseProfileBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Release profile updated", body = ReleaseProfileResponse),
        (status = 400, description = "Invalid release profile payload", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn update_release_profile(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<SaveReleaseProfileBody>,
) -> Result<Json<ReleaseProfileResponse>, ApiError> {
    state
        .check_interactive_rate_limit("quality.release_profile_update", principal.user_id)
        .await?;
    validate_vec_bound("required", body.required.len(), MAX_RELEASE_TERMS)?;
    validate_vec_bound("ignored", body.ignored.len(), MAX_RELEASE_TERMS)?;
    validate_vec_bound("tag_ids", body.tag_ids.len(), MAX_TAG_IDS)?;
    let updated = state
        .runtime
        .quality
        .update_release_profile(
            ReleaseProfileId::new(id),
            SaveReleaseProfileInput {
                name: body.name,
                enabled: body.enabled,
                media_type: body.media_type,
                required: body.required,
                ignored: body.ignored,
                indexer_id: body.indexer_id,
                tag_ids: body.tag_ids,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "quality.release_profile_updated",
            None,
            &ctx,
            json!({
                "release_profile_id": updated.id.as_i64(),
                "name": updated.name,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/quality/release-profiles/{id}",
    tag = "Quality",
    params(("id" = ReleaseProfileId, Path, description = "Release profile ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Release profile deleted"),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn delete_release_profile(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state
        .check_interactive_rate_limit("quality.release_profile_delete", principal.user_id)
        .await?;
    state
        .runtime
        .quality
        .delete_release_profile(ReleaseProfileId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "quality.release_profile_deleted",
            None,
            &ctx,
            json!({ "release_profile_id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_release_profiles, create_release_profile))
        .routes(routes!(
            get_release_profile,
            update_release_profile,
            delete_release_profile
        ))
}
