//! Mobile companion push settings HTTP routes (`/settings/mobile`).
//!
//! Owns `GET /settings/mobile` and `PUT /settings/mobile` with typed OpenAPI 3.1 DTOs,
//! interactive-session-only RBAC guards (`SessionSystemSettings`), and security audit logging.
//! Does *not* own settings validation/persistence (`marquee-core::settings::mobile`) or push
//! delivery (`marquee-core::mobile_push`).
//! Invariants: relay bearer tokens are never returned; API keys are rejected on both GET and PUT.

use std::sync::Arc;

use axum::{Extension, Json, extract::State};
use marquee_core::{MobileSettings, MobileSettingsView};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{ServerState, SessionSystemSettings};
use crate::proxy::RequestContext;

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MobileSettingsResponse {
    pub push_relay_enabled: bool,
    pub unified_push_allowed_origins: Vec<String>,
    pub include_mobile_deep_links: bool,
    pub relay_url_configured: bool,
    pub relay_effective_enabled: bool,
    pub relay_auth_configured: bool,
}

impl From<MobileSettingsView> for MobileSettingsResponse {
    fn from(v: MobileSettingsView) -> Self {
        Self {
            push_relay_enabled: v.push_relay_enabled,
            unified_push_allowed_origins: v.unified_push_allowed_origins,
            include_mobile_deep_links: v.include_mobile_deep_links,
            relay_url_configured: v.relay_url_configured,
            relay_effective_enabled: v.relay_effective_enabled,
            relay_auth_configured: v.relay_auth_configured,
        }
    }
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateMobileSettingsBody {
    #[serde(default = "super::default_true_dto")]
    pub push_relay_enabled: bool,
    #[serde(default)]
    pub unified_push_allowed_origins: Vec<String>,
    #[serde(default)]
    pub include_mobile_deep_links: bool,
}

impl From<UpdateMobileSettingsBody> for MobileSettings {
    fn from(b: UpdateMobileSettingsBody) -> Self {
        Self {
            push_relay_enabled: b.push_relay_enabled,
            unified_push_allowed_origins: b.unified_push_allowed_origins,
            include_mobile_deep_links: b.include_mobile_deep_links,
        }
    }
}

#[utoipa::path(
    get,
    path = "/settings/mobile",
    tag = "Settings",
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Mobile companion push settings", body = MobileSettingsResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive session with system.settings", body = ErrorEnvelope)
    )
)]
async fn get_mobile(
    State(state): State<Arc<ServerState>>,
    SessionSystemSettings(_principal): SessionSystemSettings,
) -> Result<Json<MobileSettingsResponse>, ApiError> {
    let view = state.runtime.settings.get_mobile_view().await?;
    Ok(Json(view.into()))
}

#[utoipa::path(
    put,
    path = "/settings/mobile",
    tag = "Settings",
    request_body = UpdateMobileSettingsBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Mobile companion push settings updated", body = MobileSettingsResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive session with system.settings", body = ErrorEnvelope)
    )
)]
async fn update_mobile(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionSystemSettings(principal): SessionSystemSettings,
    JsonObject(body): JsonObject<UpdateMobileSettingsBody>,
) -> Result<Json<MobileSettingsResponse>, ApiError> {
    let updated = state.runtime.settings.update_mobile(body.into()).await?;
    state
        .record_audit(
            Some(principal.user_id),
            "settings.mobile_updated",
            None,
            &ctx,
            json!({
                "push_relay_enabled": updated.push_relay_enabled,
                "unified_push_allowed_origins_count": updated.unified_push_allowed_origins.len(),
                "include_mobile_deep_links": updated.include_mobile_deep_links,
                "relay_effective_enabled": updated.relay_effective_enabled,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new().routes(routes!(get_mobile, update_mobile))
}
