//! Community bad release groups feed HTTP routes (`/quality/bad-groups`, `/quality/bad-groups/refresh`).
//!
//! Delegates feed persistence and upstream refreshes to `marquee-core::quality`.
//! Invariants: requires pre-body `RequireSystemSettings`, applies ops rate limits to upstream
//! refreshes (interactive limit to config-only edits), redacts `custom_url` in audit logs.

use std::sync::Arc;

use axum::{Extension, Json, extract::State};
use serde::Deserialize;
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_domain::quality::BadGroupsFeed;
use marquee_integrations::http::redact_url_secrets;

use super::super::default_true;
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{RequireSystemSettings, ServerState};
use crate::proxy::RequestContext;

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateBadGroupsFeedBody {
    /// `"trash"` | `"dictionarry"` | `"both"` | `"custom"`
    pub source: String,
    pub custom_url: Option<String>,
    #[serde(default = "default_true")]
    pub refresh: bool,
}

#[utoipa::path(
    get,
    path = "/quality/bad-groups",
    tag = "Quality",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Community bad release groups feed", body = BadGroupsFeed),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn get_bad_groups_feed(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(_principal): RequireSystemSettings,
) -> Result<Json<BadGroupsFeed>, ApiError> {
    let feed = state.runtime.quality.get_bad_groups_feed().await?;
    Ok(Json(feed))
}

#[utoipa::path(
    put,
    path = "/quality/bad-groups",
    tag = "Quality",
    request_body = UpdateBadGroupsFeedBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Updated community bad release groups feed", body = BadGroupsFeed),
        (status = 400, description = "Invalid bad groups feed payload", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope),
        (status = 503, description = "Upstream feed unavailable", body = ErrorEnvelope)
    )
)]
async fn update_bad_groups_feed(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<UpdateBadGroupsFeedBody>,
) -> Result<Json<BadGroupsFeed>, ApiError> {
    if body.refresh {
        state
            .check_ops_rate_limit("quality.bad_groups_refresh", principal.user_id)
            .await?;
    } else {
        state
            .check_interactive_rate_limit("quality.bad_groups_update", principal.user_id)
            .await?;
    }
    let feed = state
        .runtime
        .quality
        .update_bad_groups_feed(&body.source, body.custom_url.as_deref(), body.refresh)
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "quality.bad_groups_updated",
            None,
            &ctx,
            json!({
                "source": feed.source,
                "custom_url": feed.custom_url.as_deref().map(redact_url_secrets),
                "refresh": body.refresh,
            }),
        )
        .await;
    Ok(Json(feed))
}

#[utoipa::path(
    post,
    path = "/quality/bad-groups/refresh",
    tag = "Quality",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Refreshed community bad release groups feed", body = BadGroupsFeed),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope),
        (status = 503, description = "Upstream feed unavailable", body = ErrorEnvelope)
    )
)]
async fn refresh_bad_groups_feed(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
) -> Result<Json<BadGroupsFeed>, ApiError> {
    state
        .check_ops_rate_limit("quality.bad_groups_refresh", principal.user_id)
        .await?;
    let feed = state.runtime.quality.refresh_bad_groups_feed().await?;
    state
        .record_audit(
            Some(principal.user_id),
            "quality.bad_groups_refreshed",
            None,
            &ctx,
            json!({
                "source": feed.source,
                "custom_url": feed.custom_url.as_deref().map(redact_url_secrets),
                "group_count": feed.groups.len(),
            }),
        )
        .await;
    Ok(Json(feed))
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(get_bad_groups_feed, update_bad_groups_feed))
        .routes(routes!(refresh_bad_groups_feed))
}
