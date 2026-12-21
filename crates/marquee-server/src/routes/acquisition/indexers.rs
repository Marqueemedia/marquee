//! Indexer CRUD, health testing, search, RSS sync, and sweep HTTP routes (`/indexers/*`).
//!
//! Owns `utoipa` DTOs, bounded vector validation, and URL/key redaction while delegating indexer
//! management, interactive release search, and background job enqueuing to `marquee-core::acquisition`.
//! Invariants: CRUD/testing require `system.settings`; search/sync/sweep enforce `library.manage` or `queue.manage`.

use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::jobs::{DEDUP_MISSING_UPGRADE_SWEEP, DEDUP_RSS_SYNC};
use marquee_core::{
    AutoSearchOutcome, EnqueueJobRequest, EvaluatedReleaseView, IndexerView,
    JOB_MISSING_UPGRADE_SWEEP, JOB_RSS_SYNC, JOB_TARGET_SEARCH, SaveIndexerInput,
    TargetSearchResult,
};
use marquee_domain::quality::MatchedFormat;
use marquee_domain::{
    DownloadClientId, DownloadProtocol, EpisodeId, FreeleechMode, IndexerId, IndexerProtocol,
    QueueClass, TagId, VersionTargetId,
};
use marquee_integrations::IndexerCapabilities;
use marquee_integrations::http::redact_url_secrets;

use super::{
    MAX_CATEGORIES, MAX_QUERY_OVERRIDE_LEN, MAX_TAG_IDS, default_true, validate_vec_bound,
};
use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AuthUser, ServerState};
use crate::middleware::{RequireLibraryManage, RequireQueueManage, RequireSystemSettings};
use crate::proxy::RequestContext;
use crate::routes::jobs::AsyncJobAcceptedResponse;

fn default_priority() -> i32 {
    25
}

fn default_rate_limit() -> i32 {
    60
}

fn default_freeleech() -> FreeleechMode {
    FreeleechMode::None
}

#[derive(Debug, Serialize, ToSchema)]
pub struct IndexerResponse {
    pub id: IndexerId,
    pub name: String,
    pub protocol: IndexerProtocol,
    pub base_url: String,
    pub has_api_key: bool,
    pub categories: Vec<i32>,
    pub enabled: bool,
    pub enable_rss: bool,
    pub enable_interactive_search: bool,
    pub enable_automatic_search: bool,
    pub priority: i32,
    pub rate_limit_per_min: i32,
    pub minimum_seeders: i32,
    pub use_proxy: bool,
    pub download_client_id: Option<DownloadClientId>,
    pub api_path: String,
    pub additional_params: Option<String>,
    pub retention_days: Option<i32>,
    pub allow_insecure_tls: bool,
    pub total_queries: i64,
    pub total_failures: i64,
    pub consecutive_failures: i32,
    pub avg_response_ms: i32,
    pub last_error: Option<String>,
    pub backoff_until: Option<DateTime<Utc>>,
    pub last_checked_at: Option<DateTime<Utc>>,
    pub seed_ratio_limit: Option<f64>,
    pub seed_time_limit_mins: Option<i32>,
    pub season_pack_seed_time_mins: Option<i32>,
    pub freeleech_mode: FreeleechMode,
    pub skip_stalled_strikes: bool,
    pub tag_ids: Vec<TagId>,
    pub last_rss_guid: Option<String>,
    pub last_rss_pub_date: Option<DateTime<Utc>>,
    pub source: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<IndexerView> for IndexerResponse {
    fn from(v: IndexerView) -> Self {
        Self {
            id: v.id,
            name: v.name,
            protocol: v.protocol,
            base_url: v.base_url,
            has_api_key: v.has_api_key,
            categories: v.categories,
            enabled: v.enabled,
            enable_rss: v.enable_rss,
            enable_interactive_search: v.enable_interactive_search,
            enable_automatic_search: v.enable_automatic_search,
            priority: v.priority,
            rate_limit_per_min: v.rate_limit_per_min,
            minimum_seeders: v.minimum_seeders,
            use_proxy: v.use_proxy,
            download_client_id: v.download_client_id,
            api_path: v.api_path,
            additional_params: v.additional_params,
            retention_days: v.retention_days,
            allow_insecure_tls: v.allow_insecure_tls,
            total_queries: v.total_queries,
            total_failures: v.total_failures,
            consecutive_failures: v.consecutive_failures,
            avg_response_ms: v.avg_response_ms,
            last_error: v.last_error,
            backoff_until: v.backoff_until,
            last_checked_at: v.last_checked_at,
            seed_ratio_limit: v.seed_ratio_limit,
            seed_time_limit_mins: v.seed_time_limit_mins,
            season_pack_seed_time_mins: v.season_pack_seed_time_mins,
            freeleech_mode: v.freeleech_mode,
            skip_stalled_strikes: v.skip_stalled_strikes,
            tag_ids: v.tag_ids,
            last_rss_guid: v.last_rss_guid,
            last_rss_pub_date: v.last_rss_pub_date,
            source: v.source,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Deserialize, ToSchema)]
pub struct SaveIndexerBody {
    pub name: String,
    pub protocol: IndexerProtocol,
    pub base_url: String,
    #[schema(value_type = Option<String>)]
    pub api_key: Option<SecretString>,
    #[serde(default)]
    pub categories: Vec<i32>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub enable_rss: bool,
    #[serde(default = "default_true")]
    pub enable_interactive_search: bool,
    #[serde(default = "default_true")]
    pub enable_automatic_search: bool,
    #[serde(default = "default_priority")]
    pub priority: i32,
    #[serde(default = "default_rate_limit")]
    pub rate_limit_per_min: i32,
    #[serde(default)]
    pub minimum_seeders: i32,
    #[serde(default)]
    pub use_proxy: bool,
    pub download_client_id: Option<DownloadClientId>,
    pub api_path: Option<String>,
    pub additional_params: Option<String>,
    pub retention_days: Option<i32>,
    #[serde(default)]
    pub allow_insecure_tls: bool,
    pub seed_ratio_limit: Option<f64>,
    pub seed_time_limit_mins: Option<i32>,
    pub season_pack_seed_time_mins: Option<i32>,
    #[serde(default = "default_freeleech")]
    pub freeleech_mode: FreeleechMode,
    #[serde(default)]
    pub skip_stalled_strikes: bool,
    #[serde(default)]
    pub tag_ids: Vec<TagId>,
}

impl fmt::Debug for SaveIndexerBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SaveIndexerBody")
            .field("name", &self.name)
            .field("protocol", &self.protocol)
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field(
                "additional_params",
                &self.additional_params.as_ref().map(|_| "[REDACTED]"),
            )
            .finish_non_exhaustive()
    }
}

impl From<SaveIndexerBody> for SaveIndexerInput {
    fn from(b: SaveIndexerBody) -> Self {
        Self {
            name: b.name,
            protocol: b.protocol,
            base_url: b.base_url,
            api_key: b.api_key.map(|s| s.expose_secret().to_string()),
            categories: b.categories,
            enabled: b.enabled,
            enable_rss: b.enable_rss,
            enable_interactive_search: b.enable_interactive_search,
            enable_automatic_search: b.enable_automatic_search,
            priority: b.priority,
            rate_limit_per_min: b.rate_limit_per_min,
            minimum_seeders: b.minimum_seeders,
            use_proxy: b.use_proxy,
            download_client_id: b.download_client_id,
            api_path: b.api_path,
            additional_params: b.additional_params,
            retention_days: b.retention_days,
            allow_insecure_tls: b.allow_insecure_tls,
            seed_ratio_limit: b.seed_ratio_limit,
            seed_time_limit_mins: b.seed_time_limit_mins,
            season_pack_seed_time_mins: b.season_pack_seed_time_mins,
            freeleech_mode: b.freeleech_mode,
            skip_stalled_strikes: b.skip_stalled_strikes,
            tag_ids: b.tag_ids,
        }
    }
}

#[derive(Deserialize, ToSchema)]
pub struct TestIndexerConfigBody {
    pub id: Option<IndexerId>,
    pub protocol: IndexerProtocol,
    pub base_url: String,
    pub api_path: Option<String>,
    #[schema(value_type = Option<String>)]
    pub api_key: Option<SecretString>,
    #[serde(default)]
    pub allow_insecure_tls: bool,
    pub additional_params: Option<String>,
    #[serde(default)]
    pub use_proxy: Option<bool>,
}

impl fmt::Debug for TestIndexerConfigBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestIndexerConfigBody")
            .field("id", &self.id)
            .field("protocol", &self.protocol)
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("api_path", &self.api_path)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("allow_insecure_tls", &self.allow_insecure_tls)
            .field(
                "additional_params",
                &self.additional_params.as_ref().map(|_| "[REDACTED]"),
            )
            .field("use_proxy", &self.use_proxy)
            .finish()
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SearchTargetBody {
    pub version_target_id: VersionTargetId,
    pub season: Option<i32>,
    pub episode: Option<i32>,
    #[serde(default = "default_true")]
    pub interactive: bool,
    pub query_override: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct EvaluatedReleaseResponse {
    pub indexer_id: IndexerId,
    pub indexer_name: String,
    pub guid: String,
    pub title: String,
    pub download_url_redacted: String,
    pub info_url: Option<String>,
    pub protocol: DownloadProtocol,
    pub size_bytes: Option<u64>,
    pub seeders: Option<i32>,
    pub leechers: Option<i32>,
    pub peers: Option<i32>,
    pub grabs: Option<i32>,
    pub info_hash: Option<String>,
    pub published_at: Option<DateTime<Utc>>,
    pub age_hours: Option<f64>,
    pub is_freeleech: bool,
    pub flags: Vec<String>,
    pub quality: String,
    pub quality_rank: Option<usize>,
    pub matched_formats: Vec<MatchedFormat>,
    pub custom_format_score: i32,
    pub accepted: bool,
    pub rejection_reasons: Vec<String>,
    pub is_blocklisted: bool,
    pub is_upgrade: bool,
    pub matched_episode_ids: Vec<EpisodeId>,
    pub is_season_pack: bool,
}

impl From<EvaluatedReleaseView> for EvaluatedReleaseResponse {
    fn from(v: EvaluatedReleaseView) -> Self {
        Self {
            indexer_id: v.indexer_id,
            indexer_name: v.indexer_name,
            guid: v.guid,
            title: v.title,
            download_url_redacted: v.download_url_redacted,
            info_url: v.info_url.map(|u| redact_url_secrets(&u)),
            protocol: v.protocol,
            size_bytes: v.size_bytes,
            seeders: v.seeders,
            leechers: v.leechers,
            peers: v.peers,
            grabs: v.grabs,
            info_hash: v.info_hash,
            published_at: v.published_at,
            age_hours: v.age_hours,
            is_freeleech: v.is_freeleech,
            flags: v.flags,
            quality: v.quality,
            quality_rank: v.quality_rank,
            matched_formats: v.matched_formats,
            custom_format_score: v.custom_format_score,
            accepted: v.accepted,
            rejection_reasons: v.rejection_reasons,
            is_blocklisted: v.is_blocklisted,
            is_upgrade: v.is_upgrade,
            matched_episode_ids: v.matched_episode_ids,
            is_season_pack: v.is_season_pack,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct IndexerSearchTelemetryResponse {
    pub indexer_id: IndexerId,
    pub indexer_name: String,
    pub status: String,
    pub result_count: usize,
    pub latency_ms: i32,
    pub error: Option<String>,
}

impl From<marquee_core::IndexerSearchTelemetry> for IndexerSearchTelemetryResponse {
    fn from(v: marquee_core::IndexerSearchTelemetry) -> Self {
        Self {
            indexer_id: v.indexer_id,
            indexer_name: v.indexer_name,
            status: v.status,
            result_count: v.result_count,
            latency_ms: v.latency_ms,
            error: v.error,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TargetSearchResponse {
    pub version_target_id: VersionTargetId,
    pub query_used: String,
    pub has_quality_profile: bool,
    pub indexers_queried: usize,
    pub indexer_errors: Vec<String>,
    pub indexer_telemetry: Vec<IndexerSearchTelemetryResponse>,
    pub releases: Vec<EvaluatedReleaseResponse>,
    pub grabbed: usize,
    pub delayed: usize,
    pub grab_errors: Vec<String>,
}

impl From<TargetSearchResult> for TargetSearchResponse {
    fn from(v: TargetSearchResult) -> Self {
        Self {
            version_target_id: v.version_target_id,
            query_used: v.query_used,
            has_quality_profile: v.has_quality_profile,
            indexers_queried: v.indexers_queried,
            indexer_errors: v.indexer_errors,
            indexer_telemetry: v.indexer_telemetry.into_iter().map(Into::into).collect(),
            releases: v.releases.into_iter().map(Into::into).collect(),
            grabbed: 0,
            delayed: 0,
            grab_errors: Vec::new(),
        }
    }
}

impl From<AutoSearchOutcome> for TargetSearchResponse {
    fn from(v: AutoSearchOutcome) -> Self {
        let mut resp: TargetSearchResponse = v.search.into();
        resp.grabbed = v.grabbed;
        resp.delayed = v.delayed;
        resp.grab_errors = v.grab_errors;
        resp
    }
}

#[utoipa::path(
    get,
    path = "/indexers",
    tag = "Indexers",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "List indexers", body = [IndexerResponse]))
)]
async fn list_indexers(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<IndexerResponse>>, ApiError> {
    principal.require_permission("system.settings")?;
    let rows = state.runtime.acquisition.list_indexers().await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/indexers",
    tag = "Indexers",
    request_body = SaveIndexerBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 201, description = "Indexer created", body = IndexerResponse))
)]
async fn create_indexer(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Json(body): Json<SaveIndexerBody>,
) -> Result<(StatusCode, Json<IndexerResponse>), ApiError> {
    principal.require_permission("system.settings")?;
    validate_vec_bound("categories", body.categories.len(), MAX_CATEGORIES)?;
    validate_vec_bound("tag_ids", body.tag_ids.len(), MAX_TAG_IDS)?;
    let saved = state.runtime.acquisition.create_indexer(body.into()).await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.indexer_created",
            None,
            &ctx,
            json!({
                "id": saved.id.as_i64(),
                "name": saved.name,
                "protocol": saved.protocol,
                "base_url": redact_url_secrets(&saved.base_url),
            }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(saved.into())))
}

#[utoipa::path(
    get,
    path = "/indexers/{id}",
    tag = "Indexers",
    params(("id" = IndexerId, Path, description = "Indexer ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Indexer detail", body = IndexerResponse),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn get_indexer(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<IndexerResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let row = state
        .runtime
        .acquisition
        .get_indexer(IndexerId::new(id))
        .await?;
    Ok(Json(row.into()))
}

#[utoipa::path(
    patch,
    path = "/indexers/{id}",
    tag = "Indexers",
    params(("id" = IndexerId, Path, description = "Indexer ID")),
    request_body = SaveIndexerBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Indexer updated", body = IndexerResponse))
)]
async fn update_indexer(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
    Json(body): Json<SaveIndexerBody>,
) -> Result<Json<IndexerResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    validate_vec_bound("categories", body.categories.len(), MAX_CATEGORIES)?;
    validate_vec_bound("tag_ids", body.tag_ids.len(), MAX_TAG_IDS)?;
    let updated = state
        .runtime
        .acquisition
        .update_indexer(IndexerId::new(id), body.into())
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.indexer_updated",
            None,
            &ctx,
            json!({
                "id": updated.id.as_i64(),
                "name": updated.name,
                "protocol": updated.protocol,
                "base_url": redact_url_secrets(&updated.base_url),
                "enabled": updated.enabled,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/indexers/{id}",
    tag = "Indexers",
    params(("id" = IndexerId, Path, description = "Indexer ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 204, description = "Indexer deleted"))
)]
async fn delete_indexer(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("system.settings")?;
    state
        .runtime
        .acquisition
        .delete_indexer(IndexerId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "integration.indexer_deleted",
            None,
            &ctx,
            json!({ "id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/indexers/{id}/test",
    tag = "Indexers",
    params(("id" = IndexerId, Path, description = "Indexer ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Indexer capabilities probe result", body = IndexerCapabilities))
)]
async fn test_indexer(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<IndexerCapabilities>, ApiError> {
    principal.require_permission("system.settings")?;
    let caps = state
        .runtime
        .acquisition
        .test_indexer(IndexerId::new(id))
        .await?;
    Ok(Json(caps))
}

#[utoipa::path(
    post,
    path = "/indexers/test",
    tag = "Indexers",
    request_body = TestIndexerConfigBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Unsaved indexer capability test result", body = IndexerCapabilities))
)]
async fn test_indexer_config(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Json(body): Json<TestIndexerConfigBody>,
) -> Result<Json<IndexerCapabilities>, ApiError> {
    principal.require_permission("system.settings")?;
    let caps = state
        .runtime
        .acquisition
        .test_indexer_config(
            body.id,
            body.protocol,
            &body.base_url,
            body.api_path,
            body.api_key.map(|s| s.expose_secret().to_string()),
            body.allow_insecure_tls,
            body.additional_params,
            body.use_proxy,
        )
        .await?;
    Ok(Json(caps))
}

#[utoipa::path(
    post,
    path = "/indexers/{id}/reset-health",
    tag = "Indexers",
    params(("id" = IndexerId, Path, description = "Indexer ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Indexer health reset", body = IndexerResponse))
)]
async fn reset_indexer_health(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<IndexerResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let updated = state
        .runtime
        .acquisition
        .reset_indexer_health(IndexerId::new(id))
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    post,
    path = "/indexers/search",
    tag = "Indexers",
    request_body = SearchTargetBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Evaluated search results across enabled indexers", body = TargetSearchResponse))
)]
async fn search_indexers(
    State(state): State<Arc<ServerState>>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Json(body): Json<SearchTargetBody>,
) -> Result<Json<TargetSearchResponse>, ApiError> {
    principal.require_permission("library.manage")?;
    if body.season.is_some_and(|s| s < 0) {
        return Err(ApiError::validation(
            "season",
            "season must be non-negative",
        ));
    }
    if body.episode.is_some_and(|e| e < 0) {
        return Err(ApiError::validation(
            "episode",
            "episode must be non-negative",
        ));
    }
    if let Some(ref query) = body.query_override {
        if query.chars().any(char::is_control) || query.chars().count() > MAX_QUERY_OVERRIDE_LEN {
            return Err(ApiError::validation(
                "query_override",
                format!(
                    "query_override must be at most {MAX_QUERY_OVERRIDE_LEN} characters and contain no control characters"
                ),
            ));
        }
        if !body.interactive && !query.trim().is_empty() {
            return Err(ApiError::validation(
                "query_override",
                "query_override is only supported for interactive searches",
            ));
        }
    }
    let resp: TargetSearchResponse = if body.interactive {
        state
            .runtime
            .acquisition
            .search_target_with_query(
                body.version_target_id,
                body.season,
                body.episode,
                true,
                body.query_override.as_deref(),
            )
            .await?
            .into()
    } else {
        principal.require_permission("queue.manage")?;
        state
            .runtime
            .acquisition
            .auto_search_and_grab_detailed(body.version_target_id, body.season, body.episode)
            .await?
            .into()
    };
    Ok(Json(resp))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct BulkSearchTargetsBody {
    pub target_ids: Vec<VersionTargetId>,
}

const MAX_BULK_SEARCH_TARGETS: usize = 2_000;

#[utoipa::path(
    post,
    path = "/indexers/search-bulk",
    tag = "Indexers",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    request_body = BulkSearchTargetsBody,
    responses(
        (status = 202, description = "Background automatic search job queued for selected targets", body = AsyncJobAcceptedResponse),
        (status = 400, description = "Invalid target_ids payload", body = ErrorEnvelope)
    )
)]
async fn trigger_bulk_search(
    State(state): State<Arc<ServerState>>,
    RequireQueueManage(principal): RequireQueueManage,
    Json(body): Json<BulkSearchTargetsBody>,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("queue.manage")?;
    validate_vec_bound("target_ids", body.target_ids.len(), MAX_BULK_SEARCH_TARGETS)?;
    let mut seen = HashSet::with_capacity(body.target_ids.len());
    let mut unique_ids = Vec::with_capacity(body.target_ids.len());
    for tid in body.target_ids {
        let raw = tid.as_i64();
        if raw > 0 && seen.insert(raw) {
            unique_ids.push(raw);
        }
    }
    if unique_ids.is_empty() {
        return Err(ApiError::validation(
            "target_ids",
            "at least one valid target_id is required",
        ));
    }
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_TARGET_SEARCH.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: None,
            priority: 5,
            payload: json!({
                "version_target_ids": unique_ids,
            }),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

#[utoipa::path(
    post,
    path = "/indexers/rss-sync",
    tag = "Indexers",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 202, description = "RSS sync job queued", body = AsyncJobAcceptedResponse))
)]
async fn trigger_rss_sync(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("queue.manage")?;
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_RSS_SYNC.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some(DEDUP_RSS_SYNC.to_string()),
            priority: 5,
            payload: json!({}),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

#[utoipa::path(
    post,
    path = "/indexers/sweep",
    tag = "Indexers",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 202, description = "Missing/upgrade sweep job queued", body = AsyncJobAcceptedResponse))
)]
async fn trigger_missing_sweep(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("queue.manage")?;
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_MISSING_UPGRADE_SWEEP.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some(DEDUP_MISSING_UPGRADE_SWEEP.to_string()),
            priority: 5,
            payload: json!({}),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_indexers, create_indexer))
        .routes(routes!(test_indexer_config))
        .routes(routes!(search_indexers))
        .routes(routes!(trigger_bulk_search))
        .routes(routes!(trigger_rss_sync))
        .routes(routes!(trigger_missing_sweep))
        .routes(routes!(get_indexer, update_indexer, delete_indexer))
        .routes(routes!(test_indexer))
        .routes(routes!(reset_indexer_health))
}
