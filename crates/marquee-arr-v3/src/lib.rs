//! Radarr/Sonarr v3 HTTP compatibility bridge mounted under `/api/v3`, `/radarr`, `/sonarr`, and `/arr/library/{library_id}`.
//!
//! Owns router assembly, `ArrScope` isolation, API-key auth middleware (`FailedCredentialLimiter`),
//! query/path extractors (`ArrQuery`, `ArrId`, `ArrPrincipal`), and `ArrError` mapping.
//! Does *not* own business logic or direct SeaORM queries (`marquee-core` services only).
//! Invariant: keeps `/api/v3/*` RBAC at least as strict as `/api/v1/*` and redacts secrets in error logs.

#![forbid(unsafe_code)]

mod activity;
mod integrations;
mod media;
mod quality;
mod system;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{ConnectInfo, FromRequestParts, Path, Request, State},
    http::{HeaderValue, StatusCode, Uri, header, request::Parts},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use serde::Serialize;
use serde_json::{Value, json};
use tower::ServiceExt;
use url::form_urlencoded;

use marquee_core::{AppRuntime, AuthPrincipal, CoreError};
use marquee_domain::{LibraryId, MediaType};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrScope {
    Unified,
    Radarr,
    Sonarr,
    Library(LibraryId),
}

impl ArrScope {
    pub fn library_id(self) -> Option<LibraryId> {
        match self {
            Self::Library(id) => Some(id),
            _ => None,
        }
    }

    pub fn allows_library_id(self, library_id: LibraryId) -> bool {
        match self {
            Self::Library(id) => id == library_id,
            _ => true,
        }
    }

    pub fn allows_media_type(self, media_type: MediaType) -> bool {
        match self {
            Self::Radarr => media_type == MediaType::Movie,
            Self::Sonarr => matches!(media_type, MediaType::Series | MediaType::Anime),
            Self::Unified | Self::Library(_) => true,
        }
    }

    pub fn allows_library(self, library_id: LibraryId, media_type: MediaType) -> bool {
        match self {
            Self::Library(id) => id == library_id,
            Self::Radarr => media_type == MediaType::Movie,
            Self::Sonarr => matches!(media_type, MediaType::Series | MediaType::Anime),
            Self::Unified => true,
        }
    }

    pub fn scope_tag(self) -> String {
        match self {
            Self::Unified => "unified".to_string(),
            Self::Radarr => "radarr".to_string(),
            Self::Sonarr => "sonarr".to_string(),
            Self::Library(id) => format!("library:{}", id.as_i64()),
        }
    }
}

/// Resolve whether an `ArrScope` speaks Sonarr wire conventions (`ArrScope::Sonarr` or a
/// `Series`/`Anime` library-scoped endpoint) vs Radarr wire conventions.
pub(crate) async fn scope_is_sonarr(
    runtime: &AppRuntime,
    scope: ArrScope,
) -> Result<bool, ArrError> {
    match scope {
        ArrScope::Sonarr => Ok(true),
        ArrScope::Radarr | ArrScope::Unified => Ok(false),
        ArrScope::Library(lib_id) => {
            let lib = runtime.libraries.get(lib_id).await?;
            Ok(matches!(lib.media_type, MediaType::Series | MediaType::Anime))
        }
    }
}

/// Flexible Arr v3 query parameter extractor built on `url::form_urlencoded::parse`.
/// Supports BOTH repeated array parameters (`?episodeIds=1&episodeIds=2`, `?episodeIds[]=1`)
/// AND comma-separated parameters (`?episodeIds=1,2`) with case-insensitive key matching.
#[derive(Debug, Clone, Default)]
pub struct ArrQuery {
    pairs: Vec<(String, String)>,
}

impl ArrQuery {
    pub fn from_raw_query(raw: Option<&str>) -> Self {
        let pairs = raw
            .map(|q| {
                form_urlencoded::parse(q.as_bytes())
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect()
            })
            .unwrap_or_default();
        Self { pairs }
    }

    fn key_matches(actual: &str, expected: &str) -> bool {
        let clean = actual.strip_suffix("[]").unwrap_or(actual);
        clean.eq_ignore_ascii_case(expected)
    }

    pub fn has_key(&self, key: &str) -> bool {
        self.pairs.iter().any(|(k, _)| Self::key_matches(k, key))
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.pairs
            .iter()
            .find(|(k, _)| Self::key_matches(k, key))
            .map(|(_, v)| v.as_str())
    }

    pub fn get_non_empty_str(&self, key: &str) -> Option<&str> {
        self.get_str(key).map(str::trim).filter(|s| !s.is_empty())
    }

    pub fn get_i64(&self, key: &str) -> Option<i64> {
        self.get_non_empty_str(key)?.parse::<i64>().ok()
    }

    pub fn get_i32(&self, key: &str) -> Option<i32> {
        self.get_non_empty_str(key)?.parse::<i32>().ok()
    }

    pub fn get_u64(&self, key: &str) -> Option<u64> {
        self.get_non_empty_str(key)?.parse::<u64>().ok()
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        let raw = self.get_non_empty_str(key)?;
        if raw.eq_ignore_ascii_case("true") || raw == "1" {
            Some(true)
        } else if raw.eq_ignore_ascii_case("false") || raw == "0" {
            Some(false)
        } else {
            None
        }
    }

    pub fn get_strings(&self, key: &str) -> Vec<String> {
        let mut out = Vec::new();
        for (k, v) in &self.pairs {
            if Self::key_matches(k, key) {
                for part in v.split(',') {
                    let trimmed = part.trim();
                    if !trimmed.is_empty() {
                        out.push(trimmed.to_string());
                    }
                }
            }
        }
        out
    }

    pub fn get_i64_set(&self, key: &str) -> Option<HashSet<i64>> {
        let mut set = HashSet::new();
        for (k, v) in &self.pairs {
            if Self::key_matches(k, key) {
                for part in v.split(',') {
                    if let Ok(n) = part.trim().parse::<i64>() {
                        set.insert(n);
                    }
                }
            }
        }
        (!set.is_empty()).then_some(set)
    }

    pub fn page(&self) -> Option<u64> {
        self.get_u64("page")
    }

    pub fn page_size(&self) -> Option<u64> {
        self.get_u64("pageSize")
    }

    pub fn sort_key(&self) -> Option<String> {
        self.get_non_empty_str("sortKey").map(str::to_string)
    }

    pub fn sort_direction(&self) -> Option<String> {
        self.get_non_empty_str("sortDirection").map(str::to_string)
    }
}

impl<S> FromRequestParts<S> for ArrQuery
where
    S: Send + Sync,
{
    type Rejection = ArrError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self::from_raw_query(parts.uri.query()))
    }
}

#[derive(Debug, Serialize)]
pub struct ArrVersionInfo {
    pub current: &'static str,
    pub deprecated: Vec<&'static str>,
}

/// Standard Radarr/Sonarr `/api` version discovery payload.
pub async fn api_version_info() -> Json<ArrVersionInfo> {
    Json(ArrVersionInfo {
        current: "v3",
        deprecated: Vec::new(),
    })
}

/// Extractor for the authenticated `AuthPrincipal` inserted by `arr_v3_auth_middleware`.
pub struct ArrPrincipal(pub AuthPrincipal);

impl<S> FromRequestParts<S> for ArrPrincipal
where
    S: Send + Sync,
{
    type Rejection = ArrError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<AuthPrincipal>()
            .cloned()
            .map(Self)
            .ok_or_else(|| ArrError::unauthorized("Unauthorized"))
    }
}

/// Pre-body RBAC extractor requiring `queue.manage` before deserializing JSON request bodies.
pub struct ArrRequireQueueManage(pub AuthPrincipal);

impl<S> FromRequestParts<S> for ArrRequireQueueManage
where
    S: Send + Sync,
{
    type Rejection = ArrError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let ArrPrincipal(principal) = ArrPrincipal::from_request_parts(parts, state).await?;
        principal.require_permission("queue.manage")?;
        Ok(Self(principal))
    }
}

/// Pre-body RBAC extractor requiring `system.settings` before deserializing JSON request bodies.
pub struct ArrRequireSystemSettings(pub AuthPrincipal);

impl<S> FromRequestParts<S> for ArrRequireSystemSettings
where
    S: Send + Sync,
{
    type Rejection = ArrError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let ArrPrincipal(principal) = ArrPrincipal::from_request_parts(parts, state).await?;
        principal.require_permission("system.settings")?;
        Ok(Self(principal))
    }
}

/// Pre-body RBAC extractor for `POST /command`: rejects callers holding none of the command
/// permissions (`system.settings`, `queue.manage`, `library.manage`) before inspecting the body.
pub struct ArrRequireAnyCommandPermission(pub AuthPrincipal);

impl<S> FromRequestParts<S> for ArrRequireAnyCommandPermission
where
    S: Send + Sync,
{
    type Rejection = ArrError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let ArrPrincipal(principal) = ArrPrincipal::from_request_parts(parts, state).await?;
        if !principal.has_permission("system.settings")
            && !principal.has_permission("queue.manage")
            && !principal.has_permission("library.manage")
        {
            return Err(ArrError::forbidden(
                "Missing required permission (system.settings, queue.manage, or library.manage)",
            ));
        }
        Ok(Self(principal))
    }
}

/// Extractor for the active `ArrScope` inserted by scope middleware.
pub struct ArrScopeExt(pub ArrScope);

impl<S> FromRequestParts<S> for ArrScopeExt
where
    S: Send + Sync,
{
    type Rejection = ArrError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<ArrScope>()
            .copied()
            .map(Self)
            .ok_or_else(|| ArrError::internal("Missing ArrScope extension"))
    }
}

/// Nested-router-safe extractor for the `{id}` integer path parameter.
/// Works identically under `/api/v3/.../{id}` and `/arr/library/{library_id}/api/v3/.../{id}`.
pub struct ArrId(pub i64);

impl<S> FromRequestParts<S> for ArrId
where
    S: Send + Sync,
{
    type Rejection = ArrError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let Path(params) = Path::<HashMap<String, String>>::from_request_parts(parts, state)
            .await
            .map_err(|_| ArrError::bad_request("Invalid path parameters"))?;
        let raw = params
            .get("id")
            .ok_or_else(|| ArrError::bad_request("Missing 'id' path parameter"))?;
        let id = raw
            .trim()
            .parse::<i64>()
            .map_err(|_| ArrError::bad_request(format!("Invalid integer id '{raw}'")))?;
        Ok(Self(id))
    }
}

#[derive(Debug)]
pub struct ArrError {
    pub status: StatusCode,
    pub message: String,
}

impl ArrError {
    pub fn bad_request(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: msg.into(),
        }
    }

    pub fn unauthorized(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            message: msg.into(),
        }
    }

    pub fn forbidden(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            message: msg.into(),
        }
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: msg.into(),
        }
    }

    pub fn conflict(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            message: msg.into(),
        }
    }

    pub fn internal(msg: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: msg.into(),
        }
    }
}

impl From<CoreError> for ArrError {
    fn from(err: CoreError) -> Self {
        match err {
            CoreError::Validation { message, .. } | CoreError::BadRequest(message) => {
                Self::bad_request(message)
            }
            CoreError::Unauthorized(msg) => Self::unauthorized(msg),
            CoreError::Forbidden(msg) => Self::forbidden(msg),
            CoreError::NotFound(msg) => Self::not_found(msg),
            CoreError::Conflict(msg) => Self {
                status: StatusCode::CONFLICT,
                message: msg,
            },
            CoreError::TooManyRequests(msg) => Self {
                status: StatusCode::TOO_MANY_REQUESTS,
                message: msg,
            },
            CoreError::External(msg) => Self {
                status: StatusCode::BAD_GATEWAY,
                message: marquee_core::redact_secrets_in_text(&msg),
            },
            CoreError::Internal(err) => {
                let safe = marquee_core::redact_secrets_in_text(&format!("{err:?}"));
                tracing::error!(error = %safe, "arr_v3 internal error");
                Self::internal("Internal server error")
            }
        }
    }
}

impl IntoResponse for ArrError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "message": self.message }))).into_response()
    }
}

/// Resolved client IP injected by the host server's proxy-context middleware so
/// Arr v3 rate limiting keys on the trusted client IP rather than the reverse proxy.
#[derive(Debug, Clone, Copy)]
pub struct ArrClientIp(pub IpAddr);

/// Instance-owned failed-credential rate-limiter hook provided by the host server.
/// Returns `true` if the failed attempt is within quota (`401`), or `false` when the IP
/// has exceeded the failed-credential limit (`429 Too Many Requests`).
pub trait FailedCredentialLimiter: Send + Sync {
    fn record_failure(
        &self,
        client_ip: Option<IpAddr>,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + '_>>;
}

#[derive(Clone)]
struct ArrAuthState {
    runtime: Arc<AppRuntime>,
    failure_limiter: Option<Arc<dyn FailedCredentialLimiter>>,
}

fn too_many_requests_response() -> Response {
    let mut res = (
        StatusCode::TOO_MANY_REQUESTS,
        Json(json!({ "message": "Too many failed authentication attempts; please try again later" })),
    )
        .into_response();
    res.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
    res
}

async fn arr_v3_auth_middleware(
    State(auth_state): State<ArrAuthState>,
    mut req: Request,
    next: Next,
) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let client_ip = req
        .extensions()
        .get::<ArrClientIp>()
        .map(|c| c.0.to_canonical())
        .or_else(|| {
            req.extensions()
                .get::<ConnectInfo<SocketAddr>>()
                .map(|ci| ci.0.ip().to_canonical())
        });

    let (auth_source, attempted_credential, extracted_key) =
        if let Some(val) = req.headers().get("x-api-key") {
            (
                "x-api-key",
                true,
                val.to_str()
                    .ok()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
            )
        } else if let Some(auth_val) = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| {
                s.eq_ignore_ascii_case("bearer")
                    || s.as_bytes()
                        .get(..7)
                        .is_some_and(|p| p.eq_ignore_ascii_case(b"bearer "))
            })
        {
            let token = auth_val.get(7..).map(str::trim).unwrap_or("");
            ("bearer", true, (!token.is_empty()).then(|| token.to_string()))
        } else {
            let query_pair = req.uri().query().and_then(|q| {
                form_urlencoded::parse(q.as_bytes())
                    .find(|(k, _)| k.eq_ignore_ascii_case("apikey"))
                    .map(|(_, v)| v.trim().to_string())
            });
            let attempted = query_pair.is_some();
            ("query", attempted, query_pair.filter(|s| !s.is_empty()))
        };

    let Some(raw_key) = extracted_key else {
        tracing::warn!(
            method = %method,
            path = %path,
            "arr_v3 request rejected: missing API key (expected X-Api-Key header, Bearer token, or ?apikey=)"
        );
        if attempted_credential
            && let Some(ref limiter) = auth_state.failure_limiter
            && !limiter.record_failure(client_ip).await
        {
            tracing::warn!(
                method = %method,
                path = %path,
                auth_source,
                client_ip = ?client_ip,
                "arr_v3 failed credential rate limit exceeded"
            );
            return too_many_requests_response();
        }
        return ArrError::unauthorized("Unauthorized").into_response();
    };

    match auth_state.runtime.auth.authenticate_api_key(&raw_key).await {
        Ok(principal) => {
            tracing::debug!(
                method = %method,
                path = %path,
                auth_source,
                user = %principal.username,
                "arr_v3 request authenticated"
            );
            req.extensions_mut().insert(principal.clone());
            let mut res = next.run(req).await;
            res.extensions_mut().insert(principal);
            res
        }
        Err(CoreError::Forbidden(msg)) => {
            tracing::warn!(
                method = %method,
                path = %path,
                auth_source,
                reason = %msg,
                "arr_v3 request forbidden"
            );
            if let Some(ref limiter) = auth_state.failure_limiter
                && !limiter.record_failure(client_ip).await
            {
                tracing::warn!(
                    method = %method,
                    path = %path,
                    auth_source,
                    client_ip = ?client_ip,
                    "arr_v3 failed credential rate limit exceeded"
                );
                return too_many_requests_response();
            }
            ArrError::forbidden(msg).into_response()
        }
        Err(err) => {
            let safe_reason = marquee_core::redact_secrets_in_text(&err.to_string());
            tracing::warn!(
                method = %method,
                path = %path,
                auth_source,
                reason = %safe_reason,
                "arr_v3 request rejected: API key authentication failed"
            );
            if let Some(ref limiter) = auth_state.failure_limiter
                && !limiter.record_failure(client_ip).await
            {
                tracing::warn!(
                    method = %method,
                    path = %path,
                    auth_source,
                    client_ip = ?client_ip,
                    "arr_v3 failed credential rate limit exceeded"
                );
                return too_many_requests_response();
            }
            ArrError::unauthorized("Unauthorized").into_response()
        }
    }
}

async fn fixed_scope_middleware(
    State(scope): State<ArrScope>,
    mut req: Request,
    next: Next,
) -> Response {
    req.extensions_mut().insert(scope);
    next.run(req).await
}

async fn path_library_scope_middleware(
    Path(params): Path<HashMap<String, String>>,
    mut req: Request,
    next: Next,
) -> Response {
    let Some(raw) = params.get("library_id") else {
        return ArrError::bad_request("Missing library_id in path").into_response();
    };
    let Ok(library_id) = raw.trim().parse::<i64>() else {
        return ArrError::bad_request(format!("Invalid library_id '{raw}'")).into_response();
    };
    if library_id <= 0 {
        return ArrError::bad_request(format!("Invalid library_id '{raw}'")).into_response();
    }
    req.extensions_mut()
        .insert(ArrScope::Library(LibraryId::new(library_id)));
    next.run(req).await
}

async fn arr_v3_not_found() -> (StatusCode, Json<Value>) {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "message": "NotFound" })),
    )
}

/// Normalize Arr v3 request paths to match ASP.NET Core Radarr/Sonarr routing semantics:
/// ASCII case-insensitive, collapsed repeated slashes, and optional trailing slash ignored.
/// Query strings (which carry case-sensitive terms, IMDb IDs, and API keys) are preserved verbatim.
fn normalize_arr_uri(uri: &Uri) -> Option<Uri> {
    let raw_path = uri.path();
    let mut normalized = String::with_capacity(raw_path.len());
    let mut prev_slash = false;
    for ch in raw_path.chars() {
        if ch == '/' {
            if !prev_slash {
                normalized.push('/');
                prev_slash = true;
            }
        } else {
            normalized.push(ch.to_ascii_lowercase());
            prev_slash = false;
        }
    }
    if normalized.len() > 1 && normalized.ends_with('/') {
        normalized.pop();
    }
    if normalized == raw_path {
        return None;
    }
    let path_and_query = match uri.query() {
        Some(q) => format!("{normalized}?{q}"),
        None => normalized,
    };
    let mut parts = uri.clone().into_parts();
    parts.path_and_query = Some(path_and_query.parse().ok()?);
    Uri::from_parts(parts).ok()
}

fn core_v3_routes_inner() -> Router<Arc<AppRuntime>> {
    Router::new()
        // System, health, diskspace, tags, root folders, languages, config, parse
        .route("/system/status", get(system::system_status))
        .route("/health", get(system::list_health))
        .route("/diskspace", get(system::list_diskspace))
        .route("/tag", get(system::list_tags).post(system::create_tag))
        .route("/tag/detail", get(system::list_tag_details))
        .route(
            "/tag/{id}",
            get(system::get_tag)
                .put(system::update_tag)
                .delete(system::delete_tag),
        )
        .route(
            "/rootfolder",
            get(system::list_root_folders).post(system::create_root_folder),
        )
        .route(
            "/rootfolder/{id}",
            get(system::get_root_folder).delete(system::delete_root_folder),
        )
        .route("/language", get(system::list_languages))
        .route("/language/{id}", get(system::get_language))
        .route("/languageprofile", get(system::list_language_profiles))
        .route("/languageprofile/{id}", get(system::get_language_profile))
        .route(
            "/exclusions",
            get(system::list_import_exclusions).post(system::create_import_exclusion),
        )
        .route("/exclusions/paged", get(system::list_import_exclusions_paged))
        .route(
            "/exclusions/{id}",
            get(system::get_import_exclusion).delete(system::delete_import_exclusion),
        )
        .route(
            "/importlistexclusion",
            get(system::list_import_exclusions).post(system::create_import_exclusion),
        )
        .route(
            "/importlistexclusion/paged",
            get(system::list_import_exclusions_paged),
        )
        .route(
            "/importlistexclusion/{id}",
            get(system::get_import_exclusion).delete(system::delete_import_exclusion),
        )
        .route(
            "/config/naming",
            get(system::get_naming_config).put(system::update_naming_config),
        )
        .route(
            "/config/naming/{id}",
            get(system::get_naming_config_by_id).put(system::update_naming_config_by_id),
        )
        .route(
            "/config/mediamanagement",
            get(system::get_media_management_config).put(system::update_media_management_config),
        )
        .route(
            "/config/mediamanagement/{id}",
            get(system::get_media_management_config_by_id)
                .put(system::update_media_management_config_by_id),
        )
        .route("/parse", get(system::parse_release))
        // Quality profiles, definitions, custom formats, delay & release profiles
        .route("/customformat/schema", get(quality::custom_format_schema))
        .route(
            "/customformat",
            get(quality::list_custom_formats).post(quality::create_custom_format),
        )
        .route(
            "/customformat/{id}",
            get(quality::get_custom_format)
                .put(quality::update_custom_format)
                .delete(quality::delete_custom_format),
        )
        .route(
            "/qualityprofile/schema",
            get(quality::quality_profile_schema),
        )
        .route(
            "/qualityprofile",
            get(quality::list_quality_profiles).post(quality::create_quality_profile),
        )
        .route(
            "/qualityprofile/{id}",
            get(quality::get_quality_profile)
                .put(quality::update_quality_profile)
                .delete(quality::delete_quality_profile),
        )
        // Legacy Radarr/Sonarr alias used by older Overseerr/Seerr and *arr clients
        .route("/profile", get(quality::list_quality_profiles))
        .route("/profile/{id}", get(quality::get_quality_profile))
        .route(
            "/qualitydefinition",
            get(quality::list_quality_definitions).put(quality::bulk_update_quality_definitions),
        )
        .route(
            "/qualitydefinition/update",
            put(quality::bulk_update_quality_definitions),
        )
        .route(
            "/qualitydefinition/{id}",
            get(quality::get_quality_definition).put(quality::update_quality_definition),
        )
        .route(
            "/delayprofile",
            get(quality::list_delay_profiles).post(quality::create_delay_profile),
        )
        .route(
            "/delayprofile/{id}",
            get(quality::get_delay_profile)
                .put(quality::update_delay_profile)
                .delete(quality::delete_delay_profile),
        )
        .route(
            "/releaseprofile",
            get(quality::list_release_profiles).post(quality::create_release_profile),
        )
        .route(
            "/releaseprofile/{id}",
            get(quality::get_release_profile)
                .put(quality::update_release_profile)
                .delete(quality::delete_release_profile),
        )
        // Movies, Movie Files, Series, Episodes, Episode Files
        .route("/movie/lookup", get(media::lookup_movies))
        .route("/movie/lookup/tmdb", get(media::lookup_movie_by_tmdb))
        .route("/movie/lookup/imdb", get(media::lookup_movie_by_imdb))
        .route(
            "/movie",
            get(media::list_movies)
                .post(media::add_movie)
                .put(media::update_movie_from_body),
        )
        .route(
            "/movie/editor",
            put(media::bulk_edit_movies).delete(media::bulk_delete_movies),
        )
        .route(
            "/movie/{id}",
            get(media::get_movie)
                .put(media::update_movie_by_path)
                .delete(media::delete_movie),
        )
        .route("/moviefile", get(media::list_movie_files))
        .route(
            "/moviefile/{id}",
            get(media::get_movie_file).delete(media::delete_movie_file),
        )
        .route("/series/lookup", get(media::lookup_series))
        .route(
            "/series",
            get(media::list_series)
                .post(media::add_series)
                .put(media::update_series_from_body),
        )
        .route(
            "/series/editor",
            put(media::bulk_edit_series).delete(media::bulk_delete_series),
        )
        .route(
            "/series/{id}",
            get(media::get_series)
                .put(media::update_series_by_path)
                .delete(media::delete_series),
        )
        .route("/episode", get(media::list_episodes))
        .route("/episode/monitor", put(media::monitor_episodes))
        .route(
            "/episode/{id}",
            get(media::get_episode).put(media::update_episode),
        )
        .route("/episodefile", get(media::list_episode_files))
        .route(
            "/episodefile/{id}",
            get(media::get_episode_file).delete(media::delete_episode_file),
        )
        // Commands, Queue, Blocklist, Releases, Calendar, History, Wanted
        .route(
            "/command",
            get(activity::list_commands).post(activity::run_command),
        )
        .route("/command/{id}", get(activity::get_command))
        .route("/queue", get(activity::list_queue))
        .route("/queue/bulk", delete(activity::delete_queue_bulk))
        .route("/queue/details", get(activity::queue_details))
        .route("/queue/status", get(activity::queue_status))
        .route("/queue/{id}", delete(activity::delete_queue_item))
        .route("/blocklist", get(activity::list_blocklist))
        .route("/blocklist/bulk", delete(activity::delete_blocklist_bulk))
        .route("/blocklist/{id}", delete(activity::delete_blocklist_item))
        .route(
            "/release",
            get(activity::list_releases).post(activity::grab_release),
        )
        .route("/release/push", post(activity::push_release))
        .route("/calendar", get(activity::list_calendar))
        .route("/history", get(activity::list_history))
        .route("/history/since", get(activity::list_history_since))
        .route("/history/movie", get(activity::list_history_movie))
        .route("/history/series", get(activity::list_history_series))
        .route("/history/failed/{id}", post(activity::mark_history_failed))
        .route(
            "/manualimport",
            get(activity::manual_import_scan).post(activity::manual_import_execute),
        )
        .route("/rename", get(activity::rename_preview))
        .route("/wanted/missing", get(activity::list_wanted_missing))
        .route("/wanted/cutoff", get(activity::list_wanted_cutoff))
        // Indexers, Download Clients, Remote Path Mappings, Notifications, Collections
        .route("/indexer/schema", get(integrations::indexer_schema))
        .route("/indexer/test", post(integrations::test_indexer))
        .route(
            "/indexer",
            get(integrations::list_indexers).post(integrations::create_indexer),
        )
        .route(
            "/indexer/{id}",
            get(integrations::get_indexer)
                .put(integrations::update_indexer)
                .delete(integrations::delete_indexer),
        )
        .route(
            "/downloadclient/schema",
            get(integrations::download_client_schema),
        )
        .route(
            "/downloadclient/test",
            post(integrations::test_download_client),
        )
        .route(
            "/downloadclient",
            get(integrations::list_download_clients).post(integrations::create_download_client),
        )
        .route(
            "/downloadclient/{id}",
            get(integrations::get_download_client)
                .put(integrations::update_download_client)
                .delete(integrations::delete_download_client),
        )
        .route(
            "/remotepathmapping",
            get(integrations::list_remote_path_mappings)
                .post(integrations::create_remote_path_mapping),
        )
        .route(
            "/remotepathmapping/{id}",
            put(integrations::update_remote_path_mapping)
                .delete(integrations::delete_remote_path_mapping),
        )
        .route(
            "/notification/schema",
            get(integrations::notification_schema),
        )
        .route("/notification/test", post(integrations::test_notification))
        .route(
            "/notification",
            get(integrations::list_notifications).post(integrations::create_notification),
        )
        .route(
            "/notification/{id}",
            get(integrations::get_notification)
                .put(integrations::update_notification)
                .delete(integrations::delete_notification),
        )
        .route("/collection", get(integrations::list_collections))
        .route(
            "/collection/{id}",
            get(integrations::get_collection).put(integrations::update_collection),
        )
}

fn core_v3_routes(runtime: Arc<AppRuntime>) -> Router<Arc<AppRuntime>> {
    let normalized_inner: Router = core_v3_routes_inner()
        .fallback(arr_v3_not_found)
        .with_state(runtime);

    core_v3_routes_inner().fallback(move |mut req: Request| {
        let inner = normalized_inner.clone();
        async move {
            if let Some(normalized) = normalize_arr_uri(req.uri()) {
                *req.uri_mut() = normalized;
                match inner.oneshot(req).await {
                    Ok(resp) => resp,
                    Err(infallible) => match infallible {},
                }
            } else {
                arr_v3_not_found().await.into_response()
            }
        }
    })
}

/// Fixed-scope Arr v3 router for `/api/v3`, `/radarr/api/v3`, and `/sonarr/api/v3`.
pub fn router(scope: ArrScope, runtime: Arc<AppRuntime>) -> Router<Arc<AppRuntime>> {
    router_with_limiter(scope, runtime, None)
}

/// Fixed-scope Arr v3 router wired with an instance-owned failed-credential rate limiter.
pub fn router_with_limiter(
    scope: ArrScope,
    runtime: Arc<AppRuntime>,
    failure_limiter: Option<Arc<dyn FailedCredentialLimiter>>,
) -> Router<Arc<AppRuntime>> {
    let auth_state = ArrAuthState {
        runtime: runtime.clone(),
        failure_limiter,
    };
    core_v3_routes(runtime)
        .layer(middleware::from_fn_with_state(scope, fixed_scope_middleware))
        .layer(middleware::from_fn_with_state(
            auth_state,
            arr_v3_auth_middleware,
        ))
}

/// Library-scoped Arr v3 router meant to be nested at `/arr/library/{library_id}/api/v3`.
/// Extracts `library_id` from the outer path segment into `ArrScope::Library(LibraryId)`.
pub fn library_scoped_router(runtime: Arc<AppRuntime>) -> Router<Arc<AppRuntime>> {
    library_scoped_router_with_limiter(runtime, None)
}

/// Library-scoped Arr v3 router wired with an instance-owned failed-credential rate limiter.
pub fn library_scoped_router_with_limiter(
    runtime: Arc<AppRuntime>,
    failure_limiter: Option<Arc<dyn FailedCredentialLimiter>>,
) -> Router<Arc<AppRuntime>> {
    let auth_state = ArrAuthState {
        runtime: runtime.clone(),
        failure_limiter,
    };
    core_v3_routes(runtime)
        .layer(middleware::from_fn(path_library_scope_middleware))
        .layer(middleware::from_fn_with_state(
            auth_state,
            arr_v3_auth_middleware,
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arr_query_parses_repeated_csv_and_bracket_params() {
        let q = ArrQuery::from_raw_query(Some(
            "episodeIds=1&episodeIds=2,3&episodeIds[]=4&includeEpisodeFile=true&page=2&pageSize=50",
        ));
        let set = q.get_i64_set("episodeIds").unwrap();
        assert_eq!(set, HashSet::from([1, 2, 3, 4]));
        assert_eq!(q.get_bool("includeEpisodeFile"), Some(true));
        assert_eq!(q.page(), Some(2));
        assert_eq!(q.page_size(), Some(50));
        assert!(q.has_key("EPISODEIDS"));
    }

    #[test]
    fn normalize_arr_uri_handles_camel_case_slashes_and_preserves_query() {
        let u: Uri = "/qualityProfile".parse().unwrap();
        assert_eq!(normalize_arr_uri(&u).unwrap(), "/qualityprofile");

        let u: Uri = "/qualityProfile/42/?apikey=AbCdEf&term=TT12345"
            .parse()
            .unwrap();
        assert_eq!(
            normalize_arr_uri(&u).unwrap(),
            "/qualityprofile/42?apikey=AbCdEf&term=TT12345"
        );

        let u: Uri = "//rootFolder/".parse().unwrap();
        assert_eq!(normalize_arr_uri(&u).unwrap(), "/rootfolder");

        let canonical: Uri = "/qualityprofile/42?apikey=AbCdEf".parse().unwrap();
        assert!(normalize_arr_uri(&canonical).is_none());
    }
}
