//! System artwork cache statistics, sync trigger, and cache clear HTTP routes (`/system/artwork/*`).
//!
//! Delegates cache stats, `JOB_ARTWORK_SYNC` enqueueing, and disk+DB cache clearing to
//! `marquee-core::artwork` and `marquee-core::jobs`.
//! Invariants: stats/sync require `system.settings`; `DELETE /system/artwork/cache` requires an
//! interactive effective-`Admin` session (`AdminSessionUser`) and writes an audit log entry.

use std::sync::Arc;

use axum::{Extension, Json, extract::State, http::StatusCode};
use serde::Serialize;
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::jobs::DEDUP_ARTWORK_SYNC;
use marquee_core::{ArtworkCacheStats, EnqueueJobRequest, JOB_ARTWORK_SYNC};
use marquee_domain::QueueClass;

use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AdminSessionUser, RequireSystemSettings, ServerState};
use crate::proxy::RequestContext;
use crate::routes::jobs::AsyncJobAcceptedResponse;

#[derive(Debug, Serialize, ToSchema)]
pub struct ArtworkCacheStatsResponse {
    pub enabled: bool,
    pub season_posters_enabled: bool,
    pub max_mb: u64,
    pub cached_items: u64,
    pub pending_items: u64,
    pub failed_items: u64,
    pub total_bytes: u64,
    pub cache_dir: String,
}

impl From<ArtworkCacheStats> for ArtworkCacheStatsResponse {
    fn from(v: ArtworkCacheStats) -> Self {
        Self {
            enabled: v.enabled,
            season_posters_enabled: v.season_posters_enabled,
            max_mb: v.max_mb,
            cached_items: v.cached_items,
            pending_items: v.pending_items,
            failed_items: v.failed_items,
            total_bytes: v.total_bytes,
            cache_dir: v.cache_dir,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ArtworkCacheClearResponse {
    pub cleared_rows: u64,
}

#[utoipa::path(
    get,
    path = "/system/artwork/stats",
    tag = "System",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Local artwork cache statistics", body = ArtworkCacheStatsResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn artwork_stats(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(_principal): RequireSystemSettings,
) -> Result<Json<ArtworkCacheStatsResponse>, ApiError> {
    let stats = state.runtime.artwork.stats().await?;
    Ok(Json(stats.into()))
}

#[utoipa::path(
    post,
    path = "/system/artwork/sync",
    tag = "System",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 202, description = "Artwork sync job enqueued", body = AsyncJobAcceptedResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
pub(super) async fn artwork_sync(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    state
        .check_ops_rate_limit("system.artwork_sync", principal.user_id)
        .await?;
    let res = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_ARTWORK_SYNC.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some(DEDUP_ARTWORK_SYNC.to_string()),
            priority: 0,
            payload: json!({ "source": "manual" }),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "artwork.sync_triggered",
            None,
            &ctx,
            json!({ "job_id": res.job_id.as_i64() }),
        )
        .await;
    Ok((StatusCode::ACCEPTED, Json(res.into())))
}

#[utoipa::path(
    delete,
    path = "/system/artwork/cache",
    tag = "System",
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Artwork cache cleared and queued for rebuild", body = ArtworkCacheClearResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Interactive Admin session required", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope)
    )
)]
pub(super) async fn artwork_clear_cache(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AdminSessionUser(principal): AdminSessionUser,
) -> Result<Json<ArtworkCacheClearResponse>, ApiError> {
    state
        .check_ops_rate_limit("system.artwork_clear_cache", principal.user_id)
        .await?;
    let cleared_rows = state.runtime.artwork.clear_cache().await?;
    state
        .record_audit(
            Some(principal.user_id),
            "artwork.cache_cleared",
            None,
            &ctx,
            json!({ "cleared_rows": cleared_rows }),
        )
        .await;
    Ok(Json(ArtworkCacheClearResponse { cleared_rows }))
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(artwork_stats))
        .routes(routes!(artwork_sync))
        .routes(routes!(artwork_clear_cache))
}
