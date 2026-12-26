//! Metadata provider settings, connectivity tests, and rating/anime sync HTTP routes (`/settings/metadata/*`).
//!
//! Delegates TMDB/TVDB/TVmaze/MDBList/Trakt config persistence, provider tests, and sync triggers to
//! `marquee-core::settings` and `marquee-core::jobs`.
//! Invariants: all endpoints require `AuthUser` with `system.settings` and redact API keys in logs and responses.

use std::fmt;
use std::sync::Arc;

use axum::{Extension, Json, extract::State, http::StatusCode};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::jobs::{DEDUP_ANIME_MAPPING_SYNC, DEDUP_IMDB_RATINGS_SYNC};
use marquee_core::{
    EnqueueJobRequest, JOB_ANIME_MAPPING_SYNC, JOB_IMDB_RATINGS_SYNC, MetadataSettings,
    MetadataSettingsView, TvMazeTestOutcome, UpdateMetadataSettingsInput,
};
use marquee_domain::QueueClass;
use marquee_integrations::{MdbListTestOutcome, TmdbTestOutcome, TraktTestOutcome, TvdbTestOutcome};

use super::default_true_dto;
use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AuthUser, ServerState};
use crate::middleware::{RequireSystemSettings};
use crate::proxy::RequestContext;
use crate::routes::jobs::AsyncJobAcceptedResponse;

#[derive(Debug, Serialize, ToSchema)]
pub struct MetadataSettingsResponse {
    pub use_marquee_relay: bool,
    pub relay_available: bool,
    pub tmdb_mode: String,
    pub tvdb_mode: String,
    pub language: String,
    pub region: String,
    pub include_adult: bool,
    pub prefer_english_titles: bool,
    pub default_episode_ordering: String,
    pub anime_mapping_sync_enabled: bool,
    pub imdb_ratings_sync_enabled: bool,
    pub tvmaze_enabled: bool,
    pub tmdb_base_url: String,
    pub tvdb_base_url: String,
    pub mdblist_base_url: String,
    pub mdblist_ratings_sync_enabled: bool,
    pub mdblist_daily_request_budget: i32,
    pub mdblist_ratings_ttl_days: i32,
    pub trakt_base_url: String,
    pub trakt_client_id: String,
    pub artwork_cache_enabled: bool,
    pub artwork_cache_season_posters: bool,
    pub artwork_cache_max_mb: u64,
    pub has_tmdb_api_key: bool,
    pub has_tvdb_api_key: bool,
    pub has_tvdb_pin: bool,
    pub has_mdblist_api_key: bool,
    pub has_trakt_client_secret: bool,
}

impl From<MetadataSettingsView> for MetadataSettingsResponse {
    fn from(v: MetadataSettingsView) -> Self {
        Self {
            use_marquee_relay: v.settings.use_marquee_relay,
            relay_available: v.relay_available,
            tmdb_mode: v.tmdb_mode,
            tvdb_mode: v.tvdb_mode,
            language: v.settings.language,
            region: v.settings.region,
            include_adult: v.settings.include_adult,
            prefer_english_titles: v.settings.prefer_english_titles,
            default_episode_ordering: v.settings.default_episode_ordering,
            anime_mapping_sync_enabled: v.settings.anime_mapping_sync_enabled,
            imdb_ratings_sync_enabled: v.settings.imdb_ratings_sync_enabled,
            tvmaze_enabled: v.settings.tvmaze_enabled,
            tmdb_base_url: v.settings.tmdb_base_url,
            tvdb_base_url: v.settings.tvdb_base_url,
            mdblist_base_url: v.settings.mdblist_base_url,
            mdblist_ratings_sync_enabled: v.settings.mdblist_ratings_sync_enabled,
            mdblist_daily_request_budget: v.settings.mdblist_daily_request_budget,
            mdblist_ratings_ttl_days: v.settings.mdblist_ratings_ttl_days,
            trakt_base_url: v.settings.trakt_base_url,
            trakt_client_id: v.settings.trakt_client_id,
            artwork_cache_enabled: v.settings.artwork_cache_enabled,
            artwork_cache_season_posters: v.settings.artwork_cache_season_posters,
            artwork_cache_max_mb: v.settings.artwork_cache_max_mb,
            has_tmdb_api_key: v.has_tmdb_api_key,
            has_tvdb_api_key: v.has_tvdb_api_key,
            has_tvdb_pin: v.has_tvdb_pin,
            has_mdblist_api_key: v.has_mdblist_api_key,
            has_trakt_client_secret: v.has_trakt_client_secret,
        }
    }
}

fn default_mdblist_budget_dto() -> i32 {
    500
}

fn default_mdblist_ttl_dto() -> i32 {
    14
}

#[derive(Deserialize, ToSchema)]
pub struct UpdateMetadataSettingsBody {
    #[serde(default = "default_true_dto")]
    pub use_marquee_relay: bool,
    pub language: String,
    pub region: String,
    pub include_adult: bool,
    pub prefer_english_titles: bool,
    pub default_episode_ordering: String,
    pub anime_mapping_sync_enabled: bool,
    #[serde(default)]
    pub imdb_ratings_sync_enabled: bool,
    #[serde(default = "default_true_dto")]
    pub tvmaze_enabled: bool,
    #[serde(default)]
    pub tmdb_base_url: String,
    #[serde(default)]
    pub tvdb_base_url: String,
    #[serde(default)]
    pub mdblist_base_url: String,
    #[serde(default)]
    pub mdblist_ratings_sync_enabled: bool,
    #[serde(default = "default_mdblist_budget_dto")]
    pub mdblist_daily_request_budget: i32,
    #[serde(default = "default_mdblist_ttl_dto")]
    pub mdblist_ratings_ttl_days: i32,
    #[serde(default)]
    pub trakt_base_url: String,
    #[serde(default)]
    pub trakt_client_id: String,
    #[serde(default = "default_true_dto")]
    pub artwork_cache_enabled: bool,
    #[serde(default = "default_true_dto")]
    pub artwork_cache_season_posters: bool,
    #[serde(default)]
    pub artwork_cache_max_mb: u64,
    #[schema(value_type = Option<String>)]
    pub tmdb_api_key: Option<SecretString>,
    #[schema(value_type = Option<String>)]
    pub tvdb_api_key: Option<SecretString>,
    #[schema(value_type = Option<String>)]
    pub tvdb_pin: Option<SecretString>,
    #[schema(value_type = Option<String>)]
    pub mdblist_api_key: Option<SecretString>,
    #[schema(value_type = Option<String>)]
    pub trakt_client_secret: Option<SecretString>,
}

impl fmt::Debug for UpdateMetadataSettingsBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpdateMetadataSettingsBody")
            .field("language", &self.language)
            .field("region", &self.region)
            .field("tmdb_base_url", &self.tmdb_base_url)
            .field("tvdb_base_url", &self.tvdb_base_url)
            .field(
                "tmdb_api_key",
                &self.tmdb_api_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "tvdb_api_key",
                &self.tvdb_api_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("tvdb_pin", &self.tvdb_pin.as_ref().map(|_| "[REDACTED]"))
            .field("mdblist_base_url", &self.mdblist_base_url)
            .field(
                "mdblist_api_key",
                &self.mdblist_api_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("trakt_base_url", &self.trakt_base_url)
            .field("trakt_client_id", &self.trakt_client_id)
            .field(
                "trakt_client_secret",
                &self.trakt_client_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .finish_non_exhaustive()
    }
}

#[derive(Default, Deserialize, ToSchema)]
pub struct TestTraktBody {
    pub client_id: Option<String>,
    #[schema(value_type = Option<String>)]
    pub client_secret: Option<SecretString>,
    pub base_url: Option<String>,
}

impl fmt::Debug for TestTraktBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestTraktBody")
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field("base_url", &self.base_url)
            .finish()
    }
}

#[derive(Default, Deserialize, ToSchema)]
pub struct TestTmdbBody {
    #[schema(value_type = Option<String>)]
    pub api_key: Option<SecretString>,
    pub base_url: Option<String>,
}

impl fmt::Debug for TestTmdbBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestTmdbBody")
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("base_url", &self.base_url)
            .finish()
    }
}

#[derive(Default, Deserialize, ToSchema)]
pub struct TestTvdbBody {
    #[schema(value_type = Option<String>)]
    pub api_key: Option<SecretString>,
    #[schema(value_type = Option<String>)]
    pub pin: Option<SecretString>,
    pub base_url: Option<String>,
}

impl fmt::Debug for TestTvdbBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestTvdbBody")
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("pin", &self.pin.as_ref().map(|_| "[REDACTED]"))
            .field("base_url", &self.base_url)
            .finish()
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TvMazeTestResponse {
    pub ok: bool,
    pub latency_ms: u64,
}

impl From<TvMazeTestOutcome> for TvMazeTestResponse {
    fn from(v: TvMazeTestOutcome) -> Self {
        Self {
            ok: v.ok,
            latency_ms: v.latency_ms,
        }
    }
}

#[utoipa::path(
    get,
    path = "/settings/metadata",
    tag = "Settings",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Metadata provider settings (keys redacted)", body = MetadataSettingsResponse))
)]
async fn get_metadata(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<MetadataSettingsResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let cfg = state.runtime.settings.get_metadata().await?;
    Ok(Json(cfg.into()))
}

#[utoipa::path(
    put,
    path = "/settings/metadata",
    tag = "Settings",
    request_body = UpdateMetadataSettingsBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Metadata provider settings updated", body = MetadataSettingsResponse))
)]
async fn update_metadata(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Json(body): Json<UpdateMetadataSettingsBody>,
) -> Result<Json<MetadataSettingsResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let tmdb_key_updated = body.tmdb_api_key.is_some();
    let tvdb_key_updated = body.tvdb_api_key.is_some();
    let tvdb_pin_updated = body.tvdb_pin.is_some();
    let mdblist_key_updated = body.mdblist_api_key.is_some();
    let trakt_secret_updated = body.trakt_client_secret.is_some();
    let updated = state
        .runtime
        .settings
        .update_metadata(UpdateMetadataSettingsInput {
            settings: MetadataSettings {
                use_marquee_relay: body.use_marquee_relay,
                language: body.language,
                region: body.region,
                include_adult: body.include_adult,
                prefer_english_titles: body.prefer_english_titles,
                default_episode_ordering: body.default_episode_ordering,
                anime_mapping_sync_enabled: body.anime_mapping_sync_enabled,
                imdb_ratings_sync_enabled: body.imdb_ratings_sync_enabled,
                tvmaze_enabled: body.tvmaze_enabled,
                tmdb_base_url: body.tmdb_base_url,
                tvdb_base_url: body.tvdb_base_url,
                mdblist_base_url: body.mdblist_base_url,
                mdblist_ratings_sync_enabled: body.mdblist_ratings_sync_enabled,
                mdblist_daily_request_budget: body.mdblist_daily_request_budget,
                mdblist_ratings_ttl_days: body.mdblist_ratings_ttl_days,
                trakt_base_url: body.trakt_base_url,
                trakt_client_id: body.trakt_client_id,
                artwork_cache_enabled: body.artwork_cache_enabled,
                artwork_cache_season_posters: body.artwork_cache_season_posters,
                artwork_cache_max_mb: body.artwork_cache_max_mb,
            },
            tmdb_api_key: body.tmdb_api_key,
            tvdb_api_key: body.tvdb_api_key,
            tvdb_pin: body.tvdb_pin,
            mdblist_api_key: body.mdblist_api_key,
            trakt_client_secret: body.trakt_client_secret,
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "settings.metadata_updated",
            None,
            &ctx,
            json!({
                "use_marquee_relay": updated.settings.use_marquee_relay,
                "default_episode_ordering": updated.settings.default_episode_ordering.as_str(),
                "tmdb_base_url": updated.settings.tmdb_base_url,
                "tvdb_base_url": updated.settings.tvdb_base_url,
                "mdblist_base_url": updated.settings.mdblist_base_url,
                "trakt_base_url": updated.settings.trakt_base_url,
                "tmdb_key_updated": tmdb_key_updated,
                "tvdb_key_updated": tvdb_key_updated,
                "tvdb_pin_updated": tvdb_pin_updated,
                "mdblist_key_updated": mdblist_key_updated,
                "trakt_secret_updated": trakt_secret_updated,
                "tvmaze_enabled": updated.settings.tvmaze_enabled,
                "mdblist_ratings_sync_enabled": updated.settings.mdblist_ratings_sync_enabled,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    post,
    path = "/settings/metadata/tmdb/test",
    tag = "Settings",
    request_body = Option<TestTmdbBody>,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "TMDB connection test succeeded", body = TmdbTestOutcome),
        (status = 503, description = "TMDB unreachable or invalid key", body = ErrorEnvelope)
    )
)]
async fn test_tmdb(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    body: Option<Json<Option<TestTmdbBody>>>,
) -> Result<Json<TmdbTestOutcome>, ApiError> {
    principal.require_permission("system.settings")?;
    state
        .check_ops_rate_limit("settings.metadata_test", principal.user_id)
        .await?;
    let (override_key, override_url) = match body {
        Some(Json(Some(b))) => (
            b.api_key.map(|s| s.expose_secret().to_string()),
            b.base_url,
        ),
        _ => (None, None),
    };
    let res = state
        .runtime
        .settings
        .test_tmdb_with_url(override_key.as_deref(), override_url.as_deref())
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "settings.metadata_tested",
            Some("tmdb"),
            &ctx,
            json!({ "ok": res.ok, "latency_ms": res.latency_ms }),
        )
        .await;
    Ok(Json(res))
}

#[utoipa::path(
    post,
    path = "/settings/metadata/tvdb/test",
    tag = "Settings",
    request_body = Option<TestTvdbBody>,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "TVDB connection test succeeded", body = TvdbTestOutcome),
        (status = 503, description = "TVDB unreachable or invalid key", body = ErrorEnvelope)
    )
)]
async fn test_tvdb(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    body: Option<Json<Option<TestTvdbBody>>>,
) -> Result<Json<TvdbTestOutcome>, ApiError> {
    principal.require_permission("system.settings")?;
    state
        .check_ops_rate_limit("settings.metadata_test", principal.user_id)
        .await?;
    let (key, pin, base_url) = match body {
        Some(Json(Some(b))) => (
            b.api_key.map(|s| s.expose_secret().to_string()),
            b.pin.map(|s| s.expose_secret().to_string()),
            b.base_url,
        ),
        _ => (None, None, None),
    };
    let res = state
        .runtime
        .settings
        .test_tvdb_with_url(key.as_deref(), pin.as_deref(), base_url.as_deref())
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "settings.metadata_tested",
            Some("tvdb"),
            &ctx,
            json!({ "ok": res.ok, "latency_ms": res.latency_ms }),
        )
        .await;
    Ok(Json(res))
}

#[utoipa::path(
    post,
    path = "/settings/metadata/tvmaze/test",
    tag = "Settings",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "TVMaze connection test succeeded", body = TvMazeTestResponse))
)]
async fn test_tvmaze(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
) -> Result<Json<TvMazeTestResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    state
        .check_ops_rate_limit("settings.metadata_test", principal.user_id)
        .await?;
    let res = state.runtime.settings.test_tvmaze().await?;
    state
        .record_audit(
            Some(principal.user_id),
            "settings.metadata_tested",
            Some("tvmaze"),
            &ctx,
            json!({ "ok": res.ok, "latency_ms": res.latency_ms }),
        )
        .await;
    Ok(Json(res.into()))
}

#[utoipa::path(
    post,
    path = "/settings/metadata/anime/sync-mappings",
    tag = "Settings",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 202, description = "Anime Fribb mapping sync job queued", body = AsyncJobAcceptedResponse))
)]
async fn trigger_anime_mapping_sync(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("system.settings")?;
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_ANIME_MAPPING_SYNC.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some(DEDUP_ANIME_MAPPING_SYNC.to_string()),
            priority: 5,
            payload: json!({}),
            max_attempts: 2,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "settings.anime_mapping_sync_triggered",
            None,
            &ctx,
            json!({ "job_id": enqueued.job_id.as_i64() }),
        )
        .await;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

#[utoipa::path(
    post,
    path = "/settings/metadata/imdb-ratings/sync",
    tag = "Settings",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 202, description = "IMDb public ratings dataset sync job queued", body = AsyncJobAcceptedResponse))
)]
async fn trigger_imdb_ratings_sync(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("system.settings")?;
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_IMDB_RATINGS_SYNC.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some(DEDUP_IMDB_RATINGS_SYNC.to_string()),
            priority: 5,
            payload: json!({}),
            max_attempts: 2,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "settings.imdb_ratings_sync_triggered",
            None,
            &ctx,
            json!({ "job_id": enqueued.job_id.as_i64() }),
        )
        .await;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

#[utoipa::path(
    post,
    path = "/settings/metadata/mdblist/test",
    tag = "Settings",
    request_body = Option<TestTmdbBody>,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "MDBList connection test succeeded", body = MdbListTestOutcome),
        (status = 503, description = "MDBList unreachable or invalid key", body = ErrorEnvelope)
    )
)]
async fn test_mdblist(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    body: Option<Json<Option<TestTmdbBody>>>,
) -> Result<Json<MdbListTestOutcome>, ApiError> {
    principal.require_permission("system.settings")?;
    state
        .check_ops_rate_limit("settings.metadata_test", principal.user_id)
        .await?;
    let (override_key, override_url) = match body {
        Some(Json(Some(b))) => (
            b.api_key.map(|s| s.expose_secret().to_string()),
            b.base_url,
        ),
        _ => (None, None),
    };
    let res = state
        .runtime
        .settings
        .test_mdblist_with_url(override_key.as_deref(), override_url.as_deref())
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "settings.metadata_tested",
            Some("mdblist"),
            &ctx,
            json!({ "ok": res.ok, "latency_ms": res.latency_ms }),
        )
        .await;
    Ok(Json(res))
}

#[utoipa::path(
    post,
    path = "/settings/metadata/trakt/test",
    tag = "Settings",
    request_body = Option<TestTraktBody>,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Trakt connection test succeeded", body = TraktTestOutcome),
        (status = 503, description = "Trakt unreachable or invalid Client ID", body = ErrorEnvelope)
    )
)]
async fn test_trakt(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    body: Option<Json<Option<TestTraktBody>>>,
) -> Result<Json<TraktTestOutcome>, ApiError> {
    principal.require_permission("system.settings")?;
    state
        .check_ops_rate_limit("settings.metadata_test", principal.user_id)
        .await?;
    let (client_id, client_secret, base_url) = match body {
        Some(Json(Some(b))) => (
            b.client_id,
            b.client_secret.map(|s| s.expose_secret().to_string()),
            b.base_url,
        ),
        _ => (None, None, None),
    };
    let res = state
        .runtime
        .settings
        .test_trakt_with_overrides(
            client_id.as_deref(),
            client_secret.as_deref(),
            base_url.as_deref(),
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "settings.metadata_tested",
            Some("trakt"),
            &ctx,
            json!({ "ok": res.ok, "latency_ms": res.latency_ms }),
        )
        .await;
    Ok(Json(res))
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(get_metadata, update_metadata))
        .routes(routes!(test_tmdb))
        .routes(routes!(test_tvdb))
        .routes(routes!(test_tvmaze))
        .routes(routes!(test_mdblist))
        .routes(routes!(test_trakt))
        .routes(routes!(trigger_anime_mapping_sync))
        .routes(routes!(trigger_imdb_ratings_sync))
}
