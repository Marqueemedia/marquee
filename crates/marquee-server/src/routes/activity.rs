//! Normalized streaming activity HTTP routes (`/activity/*`) for Web UI and mobile apps.
//!
//! Delegates live stream aggregation, termination, history, stats, users, violations, and
//! same-origin artwork proxying to `marquee-core::activity_monitors`.
//! Does *not* own monitor CRUD/credentials (`activity_monitors.rs`).
//! Invariants: all read routes require `queue.view` (`ReadDb` only); `terminate` and `violations`
//! require `queue.manage`; viewer IP addresses are stripped unless the caller holds `queue.manage`
//! or `system.audit`; artwork responses return `nosniff` and private cache headers.

use std::sync::Arc;

use axum::{
    Extension, Json,
    body::Body,
    extract::{FromRequestParts, Path, Query, State},
    http::{StatusCode, header, request::Parts},
    response::Response,
};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{
    ActivityMonitorStatusItem, ActivityStatusView, ActivitySummaryView, AggregatedStreamsView,
    EnrichedHistoryItem, EnrichedHistoryPage, MonitorLiveError, MonitorServerEntry,
    MonitorStreamEntry, TerminateMonitorStreamInput,
};
use marquee_domain::{ActivityMonitorId, ActivityMonitorType, MediaItemId};
use marquee_integrations::activity_monitors::{
    ActiveStreamItem, ActivityMonitorCapabilities, ActivityStatsSnapshot, HistoryItem,
    HistoryQuery, MonitorServerSummary, MonitorUserPage, MonitorUserQuery, MonitorViolationPage,
    MonitorViolationQuery, StreamsSummary, TerminateStreamResult,
};

#[derive(Debug, Serialize, ToSchema)]
pub struct ActivityMonitorStatusItemDto {
    pub id: ActivityMonitorId,
    pub name: String,
    pub monitor_type: ActivityMonitorType,
    pub capabilities: ActivityMonitorCapabilities,
    pub server_name: Option<String>,
    pub last_status: Option<String>,
}

impl From<ActivityMonitorStatusItem> for ActivityMonitorStatusItemDto {
    fn from(v: ActivityMonitorStatusItem) -> Self {
        Self {
            id: v.id,
            name: v.name,
            monitor_type: v.monitor_type,
            capabilities: v.capabilities,
            server_name: v.server_name,
            last_status: v.last_status,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ActivityStatusDto {
    pub enabled: bool,
    pub monitor_count: u64,
    pub monitors: Vec<ActivityMonitorStatusItemDto>,
}

impl From<ActivityStatusView> for ActivityStatusDto {
    fn from(v: ActivityStatusView) -> Self {
        Self {
            enabled: v.enabled,
            monitor_count: v.monitor_count,
            monitors: v.monitors.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MonitorStreamEntryDto {
    pub monitor_id: ActivityMonitorId,
    pub monitor_name: String,
    pub monitor_type: ActivityMonitorType,
    pub media_server_type: Option<String>,
    pub position_secs: Option<u64>,
    pub duration_secs: Option<u64>,
    pub media_item_id: Option<MediaItemId>,
    pub tmdb_id: Option<i32>,
    pub poster_url: Option<String>,
    pub user_avatar_url: Option<String>,
    #[serde(flatten)]
    pub stream: ActiveStreamItem,
}

impl From<MonitorStreamEntry> for MonitorStreamEntryDto {
    fn from(v: MonitorStreamEntry) -> Self {
        Self {
            monitor_id: v.monitor_id,
            monitor_name: v.monitor_name,
            monitor_type: v.monitor_type,
            media_server_type: v.media_server_type,
            position_secs: v.position_secs,
            duration_secs: v.duration_secs,
            media_item_id: v.media_item_id,
            tmdb_id: v.tmdb_id,
            poster_url: v.poster_url,
            user_avatar_url: v.user_avatar_url,
            stream: v.stream,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ActivitySummaryDto {
    pub enabled: bool,
    pub monitor_count: u64,
    pub active_streams_count: u64,
    pub direct_play_count: u64,
    pub direct_stream_count: u64,
    pub transcode_count: u64,
    pub total_bandwidth_kbps: u64,
    pub lan_bandwidth_kbps: u64,
    pub wan_bandwidth_kbps: u64,
    pub recent_violations_count: Option<u64>,
}

impl From<ActivitySummaryView> for ActivitySummaryDto {
    fn from(v: ActivitySummaryView) -> Self {
        Self {
            enabled: v.enabled,
            monitor_count: v.monitor_count,
            active_streams_count: v.active_streams_count,
            direct_play_count: v.direct_play_count,
            direct_stream_count: v.direct_stream_count,
            transcode_count: v.transcode_count,
            total_bandwidth_kbps: v.total_bandwidth_kbps,
            lan_bandwidth_kbps: v.lan_bandwidth_kbps,
            wan_bandwidth_kbps: v.wan_bandwidth_kbps,
            recent_violations_count: v.recent_violations_count,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MonitorServerEntryDto {
    pub monitor_id: ActivityMonitorId,
    pub monitor_name: String,
    #[serde(flatten)]
    pub server: MonitorServerSummary,
}

impl From<MonitorServerEntry> for MonitorServerEntryDto {
    fn from(v: MonitorServerEntry) -> Self {
        Self {
            monitor_id: v.monitor_id,
            monitor_name: v.monitor_name,
            server: v.server,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MonitorLiveErrorDto {
    pub monitor_id: ActivityMonitorId,
    pub monitor_name: String,
    pub error: String,
}

impl From<MonitorLiveError> for MonitorLiveErrorDto {
    fn from(v: MonitorLiveError) -> Self {
        Self {
            monitor_id: v.monitor_id,
            monitor_name: v.monitor_name,
            error: v.error,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AggregatedStreamsDto {
    pub summary: StreamsSummary,
    pub streams: Vec<MonitorStreamEntryDto>,
    pub servers: Vec<MonitorServerEntryDto>,
    pub errors: Vec<MonitorLiveErrorDto>,
}

impl From<AggregatedStreamsView> for AggregatedStreamsDto {
    fn from(v: AggregatedStreamsView) -> Self {
        Self {
            summary: v.summary,
            streams: v.streams.into_iter().map(Into::into).collect(),
            servers: v.servers.into_iter().map(Into::into).collect(),
            errors: v.errors.into_iter().map(Into::into).collect(),
        }
    }
}

use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{AuthUser, RequireQueueManage, RequireQueueView, ServerState};
use crate::proxy::RequestContext;

#[derive(Debug, Default, Deserialize, IntoParams)]
pub struct StreamsQuery {
    pub monitor_id: Option<ActivityMonitorId>,
    pub server_id: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct TerminateStreamBody {
    pub monitor_id: ActivityMonitorId,
    pub stream_id: String,
    pub reason: Option<String>,
}

#[derive(Debug, Default, Deserialize, IntoParams)]
pub struct ActivityHistoryQuery {
    pub monitor_id: Option<ActivityMonitorId>,
    pub page: Option<u32>,
    pub page_size: Option<u32>,
    pub media_type: Option<String>,
    pub user: Option<String>,
    pub search: Option<String>,
    pub server_id: Option<String>,
    pub transcode_decision: Option<String>,
    /// When `true`, scopes watch history strictly to the signed-in caller's usernames
    /// (local + linked federated identities) and allows `library.view`/`requests.create` callers.
    pub mine: Option<bool>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct EnrichedHistoryItemDto {
    pub monitor_type: ActivityMonitorType,
    pub media_item_id: Option<MediaItemId>,
    pub tmdb_id: Option<i32>,
    pub poster_url: Option<String>,
    pub user_avatar_url: Option<String>,
    #[serde(flatten)]
    pub item: HistoryItem,
}

impl From<EnrichedHistoryItem> for EnrichedHistoryItemDto {
    fn from(v: EnrichedHistoryItem) -> Self {
        Self {
            monitor_type: v.monitor_type,
            media_item_id: v.media_item_id,
            tmdb_id: v.tmdb_id,
            poster_url: v.poster_url,
            user_avatar_url: v.user_avatar_url,
            item: v.item,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PlaybackHistoryResponse {
    pub monitor_id: ActivityMonitorId,
    pub monitor_type: ActivityMonitorType,
    pub items: Vec<EnrichedHistoryItemDto>,
    pub total: u64,
    pub page: u32,
    pub page_size: u32,
    pub has_more: bool,
}

impl From<EnrichedHistoryPage> for PlaybackHistoryResponse {
    fn from(v: EnrichedHistoryPage) -> Self {
        Self {
            monitor_id: v.monitor_id,
            monitor_type: v.monitor_type,
            items: v.items.into_iter().map(Into::into).collect(),
            total: v.total,
            page: v.page,
            page_size: v.page_size,
            has_more: v.has_more,
        }
    }
}

#[derive(Debug, Default, Deserialize, IntoParams)]
pub struct ActivityStatsQuery {
    pub monitor_id: Option<ActivityMonitorId>,
    pub days: Option<u32>,
    pub server_id: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ActivityStatsResponse {
    pub monitor_id: ActivityMonitorId,
    #[serde(flatten)]
    pub stats: ActivityStatsSnapshot,
}

#[derive(Debug, Default, Deserialize, IntoParams)]
pub struct ActivityUsersQuery {
    pub monitor_id: Option<ActivityMonitorId>,
    pub page: Option<u32>,
    pub page_size: Option<u32>,
    pub search: Option<String>,
    pub server_id: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ActivityUsersResponse {
    pub monitor_id: ActivityMonitorId,
    #[serde(flatten)]
    pub page: MonitorUserPage,
}

#[derive(Debug, Default, Deserialize, IntoParams)]
pub struct ActivityViolationsQuery {
    pub monitor_id: Option<ActivityMonitorId>,
    pub page: Option<u32>,
    pub page_size: Option<u32>,
    pub server_id: Option<String>,
    pub severity: Option<String>,
    pub acknowledged: Option<bool>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ActivityViolationsResponse {
    pub monitor_id: ActivityMonitorId,
    #[serde(flatten)]
    pub page: MonitorViolationPage,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct MonitorArtworkQuery {
    pub path: String,
    pub sig: String,
}

/// Enforces `queue.view || library.view || requests.create` during `FromRequestParts` before
/// `Path`/`Query` parsing so zero-permission callers always receive `403 Forbidden` (never `400`).
struct RequireActivityArtworkView(AuthUser);

impl FromRequestParts<Arc<ServerState>> for RequireActivityArtworkView {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState>,
    ) -> Result<Self, Self::Rejection> {
        let auth = AuthUser::from_request_parts(parts, state).await?;
        if auth.0.has_permission("queue.view")
            || auth.0.has_permission("library.view")
            || auth.0.has_permission("requests.create")
        {
            Ok(Self(auth))
        } else {
            Err(ApiError::Forbidden(
                "Missing permission to view monitor artwork".to_string(),
            ))
        }
    }
}

/// Enforces `queue.view || library.view || requests.create` during `FromRequestParts` before
/// `Query` parsing; the handler then enforces `queue.view` whenever `mine != Some(true)`.
struct RequireActivityHistoryAccess(AuthUser);

impl FromRequestParts<Arc<ServerState>> for RequireActivityHistoryAccess {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState>,
    ) -> Result<Self, Self::Rejection> {
        let auth = AuthUser::from_request_parts(parts, state).await?;
        if auth.0.has_permission("queue.view")
            || auth.0.has_permission("library.view")
            || auth.0.has_permission("requests.create")
        {
            Ok(Self(auth))
        } else {
            Err(ApiError::Forbidden(
                "Missing permission to view playback history".to_string(),
            ))
        }
    }
}

fn can_view_ip(principal: &marquee_core::AuthPrincipal) -> bool {
    principal.has_permission("queue.manage") || principal.has_permission("system.audit")
}

#[utoipa::path(
    get,
    path = "/activity/status",
    tag = "Activity",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Enabled activity monitor status for navigation gating", body = ActivityStatusDto),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Missing queue.view permission", body = ErrorEnvelope)
    )
)]
async fn activity_status(
    State(state): State<Arc<ServerState>>,
    _principal: RequireQueueView,
) -> Result<Json<ActivityStatusDto>, ApiError> {
    let status = state.runtime.activity_monitors.status().await?;
    Ok(Json(status.into()))
}

#[utoipa::path(
    get,
    path = "/activity/streams",
    tag = "Activity",
    params(StreamsQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Aggregated live streams across enabled activity monitors", body = AggregatedStreamsDto),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Missing queue.view permission", body = ErrorEnvelope),
        (status = 404, description = "Monitor not found", body = ErrorEnvelope)
    )
)]
async fn activity_streams(
    State(state): State<Arc<ServerState>>,
    RequireQueueView(principal): RequireQueueView,
    Query(q): Query<StreamsQuery>,
) -> Result<Json<AggregatedStreamsDto>, ApiError> {
    let view = state
        .runtime
        .activity_monitors
        .get_streams(q.monitor_id, q.server_id.as_deref(), can_view_ip(&principal))
        .await?;
    Ok(Json(view.into()))
}

#[utoipa::path(
    post,
    path = "/activity/streams/terminate",
    tag = "Activity",
    request_body = TerminateStreamBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Stream termination requested", body = TerminateStreamResult),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Missing queue.manage permission", body = ErrorEnvelope),
        (status = 404, description = "Monitor not found", body = ErrorEnvelope),
        (status = 502, description = "Upstream error", body = ErrorEnvelope)
    )
)]
async fn terminate_activity_stream(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireQueueManage(principal): RequireQueueManage,
    JsonObject(body): JsonObject<TerminateStreamBody>,
) -> Result<Json<TerminateStreamResult>, ApiError> {
    let result = state
        .runtime
        .activity_monitors
        .terminate_stream(
            Some(principal.user_id),
            ctx.audit_context(),
            TerminateMonitorStreamInput {
                monitor_id: body.monitor_id,
                stream_id: body.stream_id,
                reason: body.reason,
            },
        )
        .await?;
    Ok(Json(result))
}

#[utoipa::path(
    get,
    path = "/activity/summary",
    tag = "Activity",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Cached aggregate active stream counts and bandwidth summary", body = ActivitySummaryDto),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Missing queue.view permission", body = ErrorEnvelope)
    )
)]
async fn activity_summary(
    State(state): State<Arc<ServerState>>,
    RequireQueueView(principal): RequireQueueView,
) -> Result<Json<ActivitySummaryDto>, ApiError> {
    let summary = state
        .runtime
        .activity_monitors
        .get_summary(principal.has_permission("queue.manage"))
        .await?;
    Ok(Json(summary.into()))
}

#[utoipa::path(
    get,
    path = "/activity/history",
    tag = "Activity",
    params(ActivityHistoryQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated playback history", body = PlaybackHistoryResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Missing queue.view (or library.view/requests.create for mine=true) permission", body = ErrorEnvelope),
        (status = 404, description = "No enabled monitor configured", body = ErrorEnvelope),
        (status = 502, description = "Upstream error", body = ErrorEnvelope)
    )
)]
async fn activity_history(
    State(state): State<Arc<ServerState>>,
    RequireActivityHistoryAccess(AuthUser(principal)): RequireActivityHistoryAccess,
    Query(q): Query<ActivityHistoryQuery>,
) -> Result<Json<PlaybackHistoryResponse>, ApiError> {
    let is_mine = q.mine == Some(true);
    if !is_mine && !principal.has_permission("queue.view") {
        return Err(ApiError::Forbidden(
            "Missing permission: queue.view".to_string(),
        ));
    }

    let page = state
        .runtime
        .activity_monitors
        .get_history(
            q.monitor_id,
            HistoryQuery {
                page: q.page.unwrap_or(1),
                page_size: q.page_size.unwrap_or(25),
                media_type: q.media_type,
                user: if is_mine { None } else { q.user },
                search: q.search,
                server_id: q.server_id,
                transcode_decision: q.transcode_decision,
            },
            can_view_ip(&principal),
            is_mine.then_some(&principal),
        )
        .await?;
    Ok(Json(page.into()))
}

#[utoipa::path(
    get,
    path = "/activity/stats",
    tag = "Activity",
    params(ActivityStatsQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Streaming trends and top media/users statistics", body = ActivityStatsResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Missing queue.view permission", body = ErrorEnvelope),
        (status = 404, description = "No enabled monitor configured", body = ErrorEnvelope),
        (status = 502, description = "Upstream error", body = ErrorEnvelope)
    )
)]
async fn activity_stats(
    State(state): State<Arc<ServerState>>,
    RequireQueueView(principal): RequireQueueView,
    Query(q): Query<ActivityStatsQuery>,
) -> Result<Json<ActivityStatsResponse>, ApiError> {
    let (monitor_id, stats) = state
        .runtime
        .activity_monitors
        .get_stats(
            q.monitor_id,
            q.days.unwrap_or(30),
            q.server_id.as_deref(),
            principal.has_permission("queue.manage"),
        )
        .await?;
    Ok(Json(ActivityStatsResponse { monitor_id, stats }))
}

#[utoipa::path(
    get,
    path = "/activity/users",
    tag = "Activity",
    params(ActivityUsersQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Tracked users with play counts and optional Tracearr trust scores", body = ActivityUsersResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Missing queue.view permission", body = ErrorEnvelope),
        (status = 404, description = "No enabled monitor configured", body = ErrorEnvelope),
        (status = 502, description = "Upstream error", body = ErrorEnvelope)
    )
)]
async fn activity_users(
    State(state): State<Arc<ServerState>>,
    RequireQueueView(principal): RequireQueueView,
    Query(q): Query<ActivityUsersQuery>,
) -> Result<Json<ActivityUsersResponse>, ApiError> {
    let (monitor_id, page) = state
        .runtime
        .activity_monitors
        .get_users(
            q.monitor_id,
            MonitorUserQuery {
                page: q.page.unwrap_or(1),
                page_size: q.page_size.unwrap_or(25),
                search: q.search,
                server_id: q.server_id,
            },
            principal.has_permission("queue.manage"),
        )
        .await?;
    Ok(Json(ActivityUsersResponse { monitor_id, page }))
}

#[utoipa::path(
    get,
    path = "/activity/violations",
    tag = "Activity",
    params(ActivityViolationsQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Account sharing and rule violations (Tracearr)", body = ActivityViolationsResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Missing queue.manage permission", body = ErrorEnvelope),
        (status = 404, description = "No enabled monitor configured", body = ErrorEnvelope),
        (status = 502, description = "Upstream error", body = ErrorEnvelope)
    )
)]
async fn activity_violations(
    State(state): State<Arc<ServerState>>,
    _principal: RequireQueueManage,
    Query(q): Query<ActivityViolationsQuery>,
) -> Result<Json<ActivityViolationsResponse>, ApiError> {
    let (monitor_id, page) = state
        .runtime
        .activity_monitors
        .get_violations(
            q.monitor_id,
            MonitorViolationQuery {
                page: q.page.unwrap_or(1),
                page_size: q.page_size.unwrap_or(25),
                server_id: q.server_id,
                severity: q.severity,
                acknowledged: q.acknowledged,
            },
        )
        .await?;
    Ok(Json(ActivityViolationsResponse { monitor_id, page }))
}

#[utoipa::path(
    get,
    path = "/activity/monitors/{id}/artwork",
    tag = "Activity",
    params(
        ("id" = String, Path, description = "Activity monitor ID"),
        MonitorArtworkQuery
    ),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Proxied raster artwork bytes", content_type = "image/jpeg"),
        (status = 400, description = "Invalid artwork path", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Missing queue.view or library.view permission", body = ErrorEnvelope),
        (status = 404, description = "Monitor not found", body = ErrorEnvelope)
    )
)]
async fn activity_monitor_artwork(
    State(state): State<Arc<ServerState>>,
    RequireActivityArtworkView(auth): RequireActivityArtworkView,
    Path(id): Path<ActivityMonitorId>,
    Query(q): Query<MonitorArtworkQuery>,
) -> Result<Response, ApiError> {
    state
        .check_interactive_rate_limit("activity.artwork", auth.0.user_id)
        .await?;
    let valid_path = marquee_integrations::activity_monitors::validate_relative_artwork_path(&q.path)
        .map_err(|_| ApiError::validation("path", "Invalid artwork path"))?;
    if !state
        .runtime
        .activity_monitors
        .verify_artwork_sig(id, &valid_path, &q.sig)
    {
        return Err(ApiError::Forbidden(
            "Invalid or missing artwork signature".to_string(),
        ));
    }
    let payload = state
        .runtime
        .activity_monitors
        .fetch_artwork(id, &valid_path)
        .await?;
    let resp = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, payload.content_type)
        .header(header::CACHE_CONTROL, "private, max-age=300")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(Body::from(payload.bytes))
        .map_err(|e| ApiError::Internal(anyhow::anyhow!(e)))?;
    Ok(resp)
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(activity_status))
        .routes(routes!(activity_summary))
        .routes(routes!(activity_streams))
        .routes(routes!(terminate_activity_stream))
        .routes(routes!(activity_history))
        .routes(routes!(activity_stats))
        .routes(routes!(activity_users))
        .routes(routes!(activity_violations))
        .routes(routes!(activity_monitor_artwork))
}
