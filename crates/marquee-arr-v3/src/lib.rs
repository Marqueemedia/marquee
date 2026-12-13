mod activity;
mod media;
mod quality;
mod system;

use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    Json, Router,
    extract::{FromRequestParts, Path, Request, State},
    http::{StatusCode, header, request::Parts},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, put},
};
use serde::Serialize;
use serde_json::{Value, json};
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
    pub fn app_name(self) -> &'static str {
        match self {
            Self::Sonarr => "Sonarr",
            Self::Radarr | Self::Unified | Self::Library(_) => "Radarr",
        }
    }

    pub fn version(self) -> &'static str {
        match self {
            Self::Sonarr => "4.0.10.2544",
            Self::Radarr | Self::Unified | Self::Library(_) => "5.14.0.9383",
        }
    }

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

async fn arr_v3_auth_middleware(
    State(runtime): State<Arc<AppRuntime>>,
    mut req: Request,
    next: Next,
) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();

    let (auth_source, extracted_key) = if let Some(val) = req.headers().get("x-api-key") {
        (
            "x-api-key",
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
            s.as_bytes()
                .get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case(b"bearer "))
        })
    {
        let token = auth_val[7..].trim();
        ("bearer", (!token.is_empty()).then(|| token.to_string()))
    } else {
        (
            "query",
            req.uri().query().and_then(|q| {
                form_urlencoded::parse(q.as_bytes())
                    .find(|(k, _)| k.eq_ignore_ascii_case("apikey"))
                    .map(|(_, v)| v.trim().to_string())
                    .filter(|s| !s.is_empty())
            }),
        )
    };

    let Some(raw_key) = extracted_key else {
        tracing::warn!(
            method = %method,
            path = %path,
            "arr_v3 request rejected: missing API key (expected X-Api-Key header, Bearer token, or ?apikey=)"
        );
        return ArrError::unauthorized("Unauthorized").into_response();
    };

    match runtime.auth.authenticate_api_key(&raw_key).await {
        Ok(principal) => {
            tracing::debug!(
                method = %method,
                path = %path,
                auth_source,
                user = %principal.username,
                "arr_v3 request authenticated"
            );
            req.extensions_mut().insert(principal);
            next.run(req).await
        }
        Err(CoreError::Forbidden(msg)) => {
            tracing::warn!(
                method = %method,
                path = %path,
                auth_source,
                reason = %msg,
                "arr_v3 request forbidden"
            );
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

fn core_v3_routes() -> Router<Arc<AppRuntime>> {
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
            axum::routing::delete(system::delete_root_folder),
        )
        .route("/language", get(system::list_languages))
        .route("/language/{id}", get(system::get_language))
        .route("/languageprofile", get(system::list_language_profiles))
        .route(
            "/config/naming",
            get(system::get_naming_config).put(system::update_naming_config),
        )
        .route(
            "/config/mediamanagement",
            get(system::get_media_management_config).put(system::update_media_management_config),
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
            "/series/{id}",
            get(media::get_series)
                .put(media::update_series_by_path)
                .delete(media::delete_series),
        )
        .route("/episode", get(media::list_episodes))
        .route("/episode/monitor", put(media::monitor_episodes))
        .route("/episodefile", get(media::list_episode_files))
        .route(
            "/episodefile/{id}",
            get(media::get_episode_file).delete(media::delete_episode_file),
        )
        // Commands, Queue, Calendar, History, Wanted
        .route(
            "/command",
            get(activity::list_commands).post(activity::run_command),
        )
        .route("/command/{id}", get(activity::get_command))
        .route("/queue", get(activity::list_queue))
        .route("/queue/{id}", axum::routing::delete(activity::delete_queue_item))
        .route("/queue/bulk", axum::routing::delete(activity::delete_queue_bulk))
        .route("/queue/details", get(activity::queue_details))
        .route("/queue/status", get(activity::queue_status))
        .route("/calendar", get(activity::list_calendar))
        .route("/history", get(activity::list_history))
        .route("/wanted/missing", get(activity::list_wanted_missing))
        .route("/wanted/cutoff", get(activity::list_wanted_cutoff))
        .fallback(arr_v3_not_found)
}

/// Fixed-scope Arr v3 router for `/api/v3`, `/radarr/api/v3`, and `/sonarr/api/v3`.
pub fn router(scope: ArrScope, runtime: Arc<AppRuntime>) -> Router<Arc<AppRuntime>> {
    core_v3_routes()
        .layer(middleware::from_fn_with_state(scope, fixed_scope_middleware))
        .layer(middleware::from_fn_with_state(
            runtime,
            arr_v3_auth_middleware,
        ))
}

/// Library-scoped Arr v3 router meant to be nested at `/arr/library/{library_id}/api/v3`.
/// Extracts `library_id` from the outer path segment into `ArrScope::Library(LibraryId)`.
pub fn library_scoped_router(runtime: Arc<AppRuntime>) -> Router<Arc<AppRuntime>> {
    core_v3_routes()
        .layer(middleware::from_fn(path_library_scope_middleware))
        .layer(middleware::from_fn_with_state(
            runtime,
            arr_v3_auth_middleware,
        ))
}
