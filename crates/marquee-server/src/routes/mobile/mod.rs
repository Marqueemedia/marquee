//! Native mobile companion HTTP endpoints (`/mobile/handshake`, `/mobile/resolve-url`,
//! `/mobile/home`, plus `/mobile/{inbox,devices,preferences,live-activities}`).
//!
//! All handlers in this file are strictly `ReadDb`-only and delegate queries to
//! `marquee-core::read_models`; push device/inbox/Live Activity mutations live in `push.rs`.
//! Does *not* own device session auth (`routes::auth::device`).
//! Invariants: `resolve-url` never performs outbound HTTP requests to caller-supplied URLs;
//! `home` gates every admin count on the caller's live permissions.

mod push;

use std::sync::Arc;

use axum::{
    Json,
    extract::{Query, State},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{
    MobileAdminSummaryView, MobileHomeView, MobileInFlightRequestView, MobileLeavingSoonView,
    MobileResolvedUrlView,
};

use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AuthUser, RequireLibraryView, ServerState};
use crate::routes::auth::AuthProvidersResponse;
use crate::routes::dashboard::CalendarEntryResponse;

#[derive(Debug, Serialize, ToSchema)]
pub struct MobilePushCapabilitiesDto {
    pub inbox_enabled: bool,
    pub unified_push_enabled: bool,
    pub relay_enabled: bool,
    pub relay_configured: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MobileHandshakeResponse {
    pub instance_id: String,
    pub instance_name: String,
    pub server_version: String,
    pub api_version: u32,
    pub min_ios_version: String,
    pub min_android_version: String,
    pub public_url: Option<String>,
    pub mounted_base_path: String,
    pub initialized: bool,
    pub auth_providers: AuthProvidersResponse,
    pub push: MobilePushCapabilitiesDto,
    pub activity_monitor_enabled: bool,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct ResolveUrlQuery {
    /// External media URL (IMDb, TMDB, TVDB, AniList, MAL, Trakt, Letterboxd) or `marquee://media/{id}`.
    pub url: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MobileResolvedUrlDto {
    pub matched: bool,
    pub source: Option<String>,
    pub media_type: Option<String>,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub anilist_id: Option<i32>,
    pub media_item_id: Option<String>,
    pub title: Option<String>,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub in_library: bool,
    pub targets_count: u64,
    pub request_status: Option<String>,
}

impl From<MobileResolvedUrlView> for MobileResolvedUrlDto {
    fn from(v: MobileResolvedUrlView) -> Self {
        Self {
            matched: v.matched,
            source: v.source,
            media_type: v.media_type,
            tmdb_id: v.tmdb_id,
            tvdb_id: v.tvdb_id,
            imdb_id: v.imdb_id,
            anilist_id: v.anilist_id,
            media_item_id: v.media_item_id,
            title: v.title,
            year: v.year,
            poster_url: v.poster_url,
            in_library: v.in_library,
            targets_count: v.targets_count,
            request_status: v.request_status,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MobileInFlightRequestDto {
    pub id: String,
    pub media_type: String,
    pub title: String,
    pub year: Option<i32>,
    pub status: String,
    pub media_item_id: Option<String>,
    pub poster_url: Option<String>,
    pub updated_at: DateTime<Utc>,
}

impl From<MobileInFlightRequestView> for MobileInFlightRequestDto {
    fn from(v: MobileInFlightRequestView) -> Self {
        Self {
            id: v.id,
            media_type: v.media_type,
            title: v.title,
            year: v.year,
            status: v.status,
            media_item_id: v.media_item_id,
            poster_url: v.poster_url,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MobileLeavingSoonDto {
    pub id: String,
    pub media_item_id: String,
    pub version_target_id: String,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub scheduled_action_at: DateTime<Utc>,
}

impl From<MobileLeavingSoonView> for MobileLeavingSoonDto {
    fn from(v: MobileLeavingSoonView) -> Self {
        Self {
            id: v.id,
            media_item_id: v.media_item_id,
            version_target_id: v.version_target_id,
            title: v.title,
            year: v.year,
            poster_url: v.poster_url,
            scheduled_action_at: v.scheduled_action_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MobileAdminSummaryDto {
    pub pending_requests_count: Option<u64>,
    pub open_issues_count: Option<u64>,
    pub queue_active_count: Option<u64>,
    pub queue_failed_count: Option<u64>,
    pub dead_outbox_count: Option<u64>,
    pub health_warning_count: Option<u64>,
    pub active_streams_count: Option<u64>,
    pub active_transcode_count: Option<u64>,
}

impl From<MobileAdminSummaryView> for MobileAdminSummaryDto {
    fn from(v: MobileAdminSummaryView) -> Self {
        Self {
            pending_requests_count: v.pending_requests_count,
            open_issues_count: v.open_issues_count,
            queue_active_count: v.queue_active_count,
            queue_failed_count: v.queue_failed_count,
            dead_outbox_count: v.dead_outbox_count,
            health_warning_count: v.health_warning_count,
            active_streams_count: v.active_streams_count,
            active_transcode_count: v.active_transcode_count,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MobileHomeDto {
    pub in_flight_requests: Vec<MobileInFlightRequestDto>,
    pub leaving_soon: Vec<MobileLeavingSoonDto>,
    pub upcoming_calendar: Vec<CalendarEntryResponse>,
    pub unread_notifications_count: u64,
    pub admin_summary: Option<MobileAdminSummaryDto>,
}

impl From<MobileHomeView> for MobileHomeDto {
    fn from(v: MobileHomeView) -> Self {
        Self {
            in_flight_requests: v.in_flight_requests.into_iter().map(Into::into).collect(),
            leaving_soon: v.leaving_soon.into_iter().map(Into::into).collect(),
            upcoming_calendar: v.upcoming_calendar.into_iter().map(Into::into).collect(),
            unread_notifications_count: v.unread_notifications_count,
            admin_summary: v.admin_summary.map(Into::into),
        }
    }
}

#[utoipa::path(
    get,
    path = "/mobile/handshake",
    tag = "Mobile",
    responses(
        (status = 200, description = "Server capabilities, instance identity, and auth options", body = MobileHandshakeResponse)
    )
)]
async fn mobile_handshake(
    State(state): State<Arc<ServerState>>,
) -> Result<Json<MobileHandshakeResponse>, ApiError> {
    let instance_id = state.runtime.config_store.get_instance_id().await?;
    let general = state.runtime.settings.get_general_saved().await?;
    let instance_name = general
        .as_ref()
        .map(|g| g.instance_name.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Marquee".to_string());
    let initialized = state.runtime.auth.is_initialized().await?;
    let auth_providers = state.runtime.external_auth.list_providers().await?.into();
    let mobile_view = state.runtime.settings.get_mobile_view().await?;
    let activity_monitor_enabled = state
        .runtime
        .activity_monitors
        .has_enabled_monitor()
        .await?;
    let proxy = state.proxy.snapshot();
    let public_url = proxy.public_origin.as_deref().map(|origin| {
        let base = proxy.mounted_base_path.trim_end_matches('/');
        format!("{origin}{base}")
    });

    Ok(Json(MobileHandshakeResponse {
        instance_id,
        instance_name,
        server_version: env!("CARGO_PKG_VERSION").to_string(),
        api_version: 1,
        min_ios_version: "0.1.0".to_string(),
        min_android_version: "0.1.0".to_string(),
        public_url,
        mounted_base_path: proxy.mounted_base_path.clone(),
        initialized,
        auth_providers,
        push: MobilePushCapabilitiesDto {
            inbox_enabled: true,
            unified_push_enabled: true,
            relay_enabled: mobile_view.relay_effective_enabled,
            relay_configured: mobile_view.relay_url_configured,
        },
        activity_monitor_enabled,
    }))
}

#[utoipa::path(
    get,
    path = "/mobile/resolve-url",
    tag = "Mobile",
    params(ResolveUrlQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Resolved media entity metadata", body = MobileResolvedUrlDto),
        (status = 400, description = "Invalid URL parameter", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Missing library.view permission", body = ErrorEnvelope)
    )
)]
async fn mobile_resolve_url(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(principal): RequireLibraryView,
    Query(q): Query<ResolveUrlQuery>,
) -> Result<Json<MobileResolvedUrlDto>, ApiError> {
    state
        .check_interactive_rate_limit("mobile_resolve_url", principal.user_id)
        .await?;
    let trimmed = q.url.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return Err(ApiError::validation(
            "url",
            "url must be between 1 and 2048 characters",
        ));
    }
    let resolved = state
        .runtime
        .read_models
        .resolve_mobile_url(&principal, trimmed)
        .await?;
    Ok(Json(resolved.into()))
}

#[utoipa::path(
    get,
    path = "/mobile/home",
    tag = "Mobile",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Permission-filtered composite mobile home summary", body = MobileHomeDto),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope)
    )
)]
async fn mobile_home(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<MobileHomeDto>, ApiError> {
    let health_warning_count = if principal.has_permission("system.settings") {
        Some(state.runtime.system.health().await?.len() as u64)
    } else {
        None
    };
    let activity_counts = if principal.has_permission("queue.view") {
        state.runtime.activity_monitors.cached_stream_counts().await
    } else {
        None
    };
    let view = state
        .runtime
        .read_models
        .get_mobile_home(&principal, health_warning_count, activity_counts)
        .await?;
    Ok(Json(view.into()))
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(mobile_handshake))
        .routes(routes!(mobile_resolve_url))
        .routes(routes!(mobile_home))
        .merge(push::router())
}
