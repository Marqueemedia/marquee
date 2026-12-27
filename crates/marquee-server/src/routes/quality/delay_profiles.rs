//! Delay profile CRUD HTTP routes (`/quality/delay-profiles/*`).
//!
//! Owns delay profile DTOs and tag bounds while delegating protocol/delay rule persistence to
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

use marquee_core::{DelayProfileView, PreferredProtocol, SaveDelayProfileInput};
use marquee_domain::{DelayProfileId, RuleMediaScope, TagId};

use super::{MAX_TAG_IDS, default_true, validate_vec_bound};
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{RequireSystemSettings, ServerState};
use crate::proxy::RequestContext;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PreferredProtocolDto {
    Usenet,
    Torrent,
    None,
}

impl From<PreferredProtocol> for PreferredProtocolDto {
    fn from(p: PreferredProtocol) -> Self {
        match p {
            PreferredProtocol::Usenet => Self::Usenet,
            PreferredProtocol::Torrent => Self::Torrent,
            PreferredProtocol::None => Self::None,
        }
    }
}

impl From<PreferredProtocolDto> for PreferredProtocol {
    fn from(p: PreferredProtocolDto) -> Self {
        match p {
            PreferredProtocolDto::Usenet => Self::Usenet,
            PreferredProtocolDto::Torrent => Self::Torrent,
            PreferredProtocolDto::None => Self::None,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DelayProfileResponse {
    pub id: DelayProfileId,
    pub name: String,
    pub priority: i32,
    pub enabled: bool,
    pub is_default: bool,
    pub media_type: RuleMediaScope,
    pub enable_usenet: bool,
    pub enable_torrent: bool,
    pub preferred_protocol: PreferredProtocolDto,
    pub usenet_delay_mins: i32,
    pub torrent_delay_mins: i32,
    pub fallback_protocol_delay_mins: i32,
    pub min_usenet_age_mins: i32,
    pub bypass_if_highest_quality: bool,
    pub bypass_if_above_cf_score: Option<i32>,
    pub tag_ids: Vec<TagId>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<DelayProfileView> for DelayProfileResponse {
    fn from(v: DelayProfileView) -> Self {
        Self {
            id: v.id,
            name: v.name,
            priority: v.priority,
            enabled: v.enabled,
            is_default: v.is_default,
            media_type: v.media_type,
            enable_usenet: v.enable_usenet,
            enable_torrent: v.enable_torrent,
            preferred_protocol: v.preferred_protocol.into(),
            usenet_delay_mins: v.usenet_delay_mins,
            torrent_delay_mins: v.torrent_delay_mins,
            fallback_protocol_delay_mins: v.fallback_protocol_delay_mins,
            min_usenet_age_mins: v.min_usenet_age_mins,
            bypass_if_highest_quality: v.bypass_if_highest_quality,
            bypass_if_above_cf_score: v.bypass_if_above_cf_score,
            tag_ids: v.tag_ids,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

fn default_pref_proto() -> PreferredProtocolDto {
    PreferredProtocolDto::Usenet
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SaveDelayProfileBody {
    pub name: String,
    #[serde(default)]
    pub priority: i32,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub media_type: RuleMediaScope,
    #[serde(default = "default_true")]
    pub enable_usenet: bool,
    #[serde(default = "default_true")]
    pub enable_torrent: bool,
    #[serde(default = "default_pref_proto")]
    pub preferred_protocol: PreferredProtocolDto,
    #[serde(default)]
    pub usenet_delay_mins: i32,
    #[serde(default)]
    pub torrent_delay_mins: i32,
    #[serde(default)]
    pub fallback_protocol_delay_mins: i32,
    #[serde(default)]
    pub min_usenet_age_mins: i32,
    #[serde(default = "default_true")]
    pub bypass_if_highest_quality: bool,
    pub bypass_if_above_cf_score: Option<i32>,
    #[serde(default)]
    pub tag_ids: Vec<TagId>,
}

#[utoipa::path(
    get,
    path = "/quality/delay-profiles",
    tag = "Quality",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "List delay profiles", body = [DelayProfileResponse]),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn list_delay_profiles(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(_principal): RequireSystemSettings,
) -> Result<Json<Vec<DelayProfileResponse>>, ApiError> {
    let rows = state.runtime.quality.list_delay_profiles().await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/quality/delay-profiles",
    tag = "Quality",
    request_body = SaveDelayProfileBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Delay profile created", body = DelayProfileResponse),
        (status = 400, description = "Invalid delay profile payload", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn create_delay_profile(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<SaveDelayProfileBody>,
) -> Result<(StatusCode, Json<DelayProfileResponse>), ApiError> {
    state
        .check_interactive_rate_limit("quality.delay_profile_create", principal.user_id)
        .await?;
    validate_vec_bound("tag_ids", body.tag_ids.len(), MAX_TAG_IDS)?;
    let saved = state
        .runtime
        .quality
        .create_delay_profile(SaveDelayProfileInput {
            name: body.name,
            priority: body.priority,
            enabled: body.enabled,
            is_default: body.is_default,
            media_type: body.media_type,
            enable_usenet: body.enable_usenet,
            enable_torrent: body.enable_torrent,
            preferred_protocol: body.preferred_protocol.into(),
            usenet_delay_mins: body.usenet_delay_mins,
            torrent_delay_mins: body.torrent_delay_mins,
            fallback_protocol_delay_mins: body.fallback_protocol_delay_mins,
            min_usenet_age_mins: body.min_usenet_age_mins,
            bypass_if_highest_quality: body.bypass_if_highest_quality,
            bypass_if_above_cf_score: body.bypass_if_above_cf_score,
            tag_ids: body.tag_ids,
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "quality.delay_profile_created",
            None,
            &ctx,
            json!({
                "delay_profile_id": saved.id.as_i64(),
                "name": saved.name,
            }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(saved.into())))
}

#[utoipa::path(
    get,
    path = "/quality/delay-profiles/{id}",
    tag = "Quality",
    params(("id" = DelayProfileId, Path, description = "Delay profile ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Delay profile detail", body = DelayProfileResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn get_delay_profile(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(_principal): RequireSystemSettings,
    Path(id): Path<i64>,
) -> Result<Json<DelayProfileResponse>, ApiError> {
    let dp = state
        .runtime
        .quality
        .get_delay_profile(DelayProfileId::new(id))
        .await?;
    Ok(Json(dp.into()))
}

#[utoipa::path(
    patch,
    path = "/quality/delay-profiles/{id}",
    tag = "Quality",
    params(("id" = DelayProfileId, Path, description = "Delay profile ID")),
    request_body = SaveDelayProfileBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Delay profile updated", body = DelayProfileResponse),
        (status = 400, description = "Invalid delay profile payload", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn update_delay_profile(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<SaveDelayProfileBody>,
) -> Result<Json<DelayProfileResponse>, ApiError> {
    state
        .check_interactive_rate_limit("quality.delay_profile_update", principal.user_id)
        .await?;
    validate_vec_bound("tag_ids", body.tag_ids.len(), MAX_TAG_IDS)?;
    let updated = state
        .runtime
        .quality
        .update_delay_profile(
            DelayProfileId::new(id),
            SaveDelayProfileInput {
                name: body.name,
                priority: body.priority,
                enabled: body.enabled,
                is_default: body.is_default,
                media_type: body.media_type,
                enable_usenet: body.enable_usenet,
                enable_torrent: body.enable_torrent,
                preferred_protocol: body.preferred_protocol.into(),
                usenet_delay_mins: body.usenet_delay_mins,
                torrent_delay_mins: body.torrent_delay_mins,
                fallback_protocol_delay_mins: body.fallback_protocol_delay_mins,
                min_usenet_age_mins: body.min_usenet_age_mins,
                bypass_if_highest_quality: body.bypass_if_highest_quality,
                bypass_if_above_cf_score: body.bypass_if_above_cf_score,
                tag_ids: body.tag_ids,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "quality.delay_profile_updated",
            None,
            &ctx,
            json!({
                "delay_profile_id": updated.id.as_i64(),
                "name": updated.name,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/quality/delay-profiles/{id}",
    tag = "Quality",
    params(("id" = DelayProfileId, Path, description = "Delay profile ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Delay profile deleted"),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
async fn delete_delay_profile(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state
        .check_interactive_rate_limit("quality.delay_profile_delete", principal.user_id)
        .await?;
    state
        .runtime
        .quality
        .delete_delay_profile(DelayProfileId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "quality.delay_profile_deleted",
            None,
            &ctx,
            json!({ "delay_profile_id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_delay_profiles, create_delay_profile))
        .routes(routes!(
            get_delay_profile,
            update_delay_profile,
            delete_delay_profile
        ))
}
