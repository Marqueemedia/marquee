//! Root and Arr-scoped `/MediaCover/*` and `/MediaCoverProxy/*` route aliases.
//!
//! Owns `mediacover_routes()` mounting `/MediaCover/*`, `/MediaCoverProxy/*`, and scoped
//! `/radarr/*`, `/sonarr/*`, and `/arr/library/{library_id}/*` aliases (plus lowercase variants),
//! delegating scoping, HMAC verification, and response generation to `marquee_arr_v3`.
//! Does *not* own disk storage (`marquee-core::artwork`) or `/api/v1/artwork/*` routes.
//! Invariants: never unauthenticated; enforces `library.view`, `ArrScope` isolation, and
//! failed-credential rate limiting (`api_key_failure_limiter` / `cookie_failure_limiter`).

use std::sync::Arc;

use axum::{
    Router,
    extract::{FromRequestParts, OriginalUri, Path, State},
    http::{HeaderMap, StatusCode, request::Parts},
    middleware,
    response::{IntoResponse, Response},
    routing::get,
};
use url::form_urlencoded;

use marquee_arr_v3::{
    ArrScope, serve_collection_mediacover, serve_proxy_mediacover, serve_scoped_mediacover,
};
use marquee_core::AuthPrincipal;
use marquee_domain::LibraryId;

use crate::error::ApiError;
use crate::middleware::{
    API_KEY_HEADER_NAME, AuditActor, AuditActorSlot, AuthUser, ServerState,
    check_failed_credential_rate_limit, security_audit_middleware,
};
use crate::proxy::RequestContext;

#[derive(Debug, Default)]
pub(super) struct MediaCoverQuery {
    apikey_present: bool,
    apikey: Option<String>,
    last_write: Option<String>,
}

impl MediaCoverQuery {
    fn from_raw_query(raw: Option<&str>) -> Self {
        let mut out = Self::default();
        if let Some(q) = raw {
            for (k, v) in form_urlencoded::parse(q.as_bytes()) {
                if k.eq_ignore_ascii_case("apikey") {
                    out.apikey_present = true;
                    let trimmed = v.trim();
                    if !trimmed.is_empty() && out.apikey.is_none() {
                        out.apikey = Some(trimmed.to_string());
                    }
                } else if k.eq_ignore_ascii_case("lastwrite") && out.last_write.is_none() {
                    let trimmed = v.trim();
                    if !trimmed.is_empty() {
                        out.last_write = Some(trimmed.to_string());
                    }
                }
            }
        }
        out
    }
}

impl<S> FromRequestParts<S> for MediaCoverQuery
where
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self::from_raw_query(parts.uri.query()))
    }
}

/// Auth extractor for `/MediaCover/*` routes supporting `X-Api-Key`, `Authorization: Bearer`,
/// `?apikey=`, and session cookies while reusing `AuthUser` for Forward-Auth and failure limiting.
struct MediaCoverAuth(AuthPrincipal);

impl FromRequestParts<Arc<ServerState>> for MediaCoverAuth {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState>,
    ) -> Result<Self, Self::Rejection> {
        let has_bearer = parts
            .headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .is_some_and(|s| {
                s.as_bytes()
                    .get(..7)
                    .is_some_and(|p| p.eq_ignore_ascii_case(b"bearer "))
            });
        if parts.headers.contains_key(API_KEY_HEADER_NAME) || has_bearer {
            let principal = AuthUser::from_request_parts(parts, state).await?.0;
            principal.require_permission("library.view")?;
            return Ok(Self(principal));
        }
        let query = MediaCoverQuery::from_raw_query(parts.uri.query());
        if query.apikey_present {
            let req_ctx = parts.extensions.get::<RequestContext>().cloned();
            let req_path = parts
                .extensions
                .get::<OriginalUri>()
                .map(|u| u.0.path().to_string())
                .unwrap_or_else(|| parts.uri.path().to_string());
            let Some(raw_key) = query.apikey.as_deref() else {
                return Err(check_failed_credential_rate_limit(
                    state,
                    req_ctx.as_ref(),
                    "query",
                    &req_path,
                    ApiError::Unauthorized("Unauthorized".to_string()),
                )
                .await);
            };
            return match state.runtime.auth.authenticate_api_key(raw_key).await {
                Ok(principal) => {
                    tracing::Span::current()
                        .record("user_id", tracing::field::display(&principal.user_id));
                    if let Some(slot) = parts.extensions.get::<AuditActorSlot>() {
                        slot.set(AuditActor {
                            user_id: principal.user_id,
                            username: principal.username.clone(),
                            auth_method: principal.auth_method,
                        });
                    }
                    principal.require_permission("library.view")?;
                    Ok(Self(principal))
                }
                Err(marquee_core::CoreError::Forbidden(msg)) => {
                    Err(check_failed_credential_rate_limit(
                        state,
                        req_ctx.as_ref(),
                        "query",
                        &req_path,
                        ApiError::Forbidden(msg),
                    )
                    .await)
                }
                Err(marquee_core::CoreError::Internal(err)) => {
                    let safe = marquee_core::redact_secrets_in_text(&format!("{err:?}"));
                    tracing::error!(error = %safe, "mediacover API key auth internal error");
                    Err(ApiError::Internal(anyhow::anyhow!("Internal server error")))
                }
                Err(_) => Err(check_failed_credential_rate_limit(
                    state,
                    req_ctx.as_ref(),
                    "query",
                    &req_path,
                    ApiError::Unauthorized("Unauthorized".to_string()),
                )
                .await),
            };
        }
        let principal = AuthUser::from_request_parts(parts, state).await?.0;
        principal.require_permission("library.view")?;
        Ok(Self(principal))
    }
}

async fn handle_target_cover(
    state: Arc<ServerState>,
    scope: ArrScope,
    id: i64,
    filename: String,
    headers: HeaderMap,
    query: MediaCoverQuery,
    principal: AuthPrincipal,
) -> Response {
    let has_lw = query
        .last_write
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    match serve_scoped_mediacover(&state.runtime, scope, &principal, id, &filename, &headers, has_lw)
        .await
    {
        Ok(resp) => resp,
        Err(err) => err.into_response(),
    }
}

async fn handle_collection_cover(
    state: Arc<ServerState>,
    scope: ArrScope,
    id: i64,
    filename: String,
    headers: HeaderMap,
    query: MediaCoverQuery,
    principal: AuthPrincipal,
) -> Response {
    let has_lw = query
        .last_write
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    match serve_collection_mediacover(
        &state.runtime,
        scope,
        &principal,
        id,
        &filename,
        &headers,
        has_lw,
    )
    .await
    {
        Ok(resp) => resp,
        Err(err) => err.into_response(),
    }
}

fn fixed_scope_mediacover_router(scope: ArrScope) -> Router<Arc<ServerState>> {
    let target_handler = move |State(state): State<Arc<ServerState>>,
                               MediaCoverAuth(principal): MediaCoverAuth,
                               Path((id, filename)): Path<(i64, String)>,
                               headers: HeaderMap,
                               query: MediaCoverQuery| async move {
        handle_target_cover(state, scope, id, filename, headers, query, principal).await
    };
    let col_handler = move |State(state): State<Arc<ServerState>>,
                            MediaCoverAuth(principal): MediaCoverAuth,
                            Path((id, filename)): Path<(i64, String)>,
                            headers: HeaderMap,
                            query: MediaCoverQuery| async move {
        handle_collection_cover(state, scope, id, filename, headers, query, principal).await
    };

    Router::new()
        .route("/Collection/{id}/{filename}", get(col_handler))
        .route("/collection/{id}/{filename}", get(col_handler))
        .route("/{id}/{filename}", get(target_handler))
}

fn library_scope_mediacover_router() -> Router<Arc<ServerState>> {
    async fn target_handler(
        State(state): State<Arc<ServerState>>,
        MediaCoverAuth(principal): MediaCoverAuth,
        Path((library_id, id, filename)): Path<(i64, i64, String)>,
        headers: HeaderMap,
        query: MediaCoverQuery,
    ) -> Response {
        if library_id <= 0 {
            return StatusCode::NOT_FOUND.into_response();
        }
        handle_target_cover(
            state,
            ArrScope::Library(LibraryId::new(library_id)),
            id,
            filename,
            headers,
            query,
            principal,
        )
        .await
    }
    async fn col_handler(
        State(state): State<Arc<ServerState>>,
        MediaCoverAuth(principal): MediaCoverAuth,
        Path((library_id, id, filename)): Path<(i64, i64, String)>,
        headers: HeaderMap,
        query: MediaCoverQuery,
    ) -> Response {
        if library_id <= 0 {
            return StatusCode::NOT_FOUND.into_response();
        }
        handle_collection_cover(
            state,
            ArrScope::Library(LibraryId::new(library_id)),
            id,
            filename,
            headers,
            query,
            principal,
        )
        .await
    }

    Router::new()
        .route(
            "/arr/library/{library_id}/MediaCover/Collection/{id}/{filename}",
            get(col_handler),
        )
        .route(
            "/arr/library/{library_id}/MediaCover/collection/{id}/{filename}",
            get(col_handler),
        )
        .route(
            "/arr/library/{library_id}/mediacover/Collection/{id}/{filename}",
            get(col_handler),
        )
        .route(
            "/arr/library/{library_id}/mediacover/collection/{id}/{filename}",
            get(col_handler),
        )
        .route(
            "/arr/library/{library_id}/MediaCover/{id}/{filename}",
            get(target_handler),
        )
        .route(
            "/arr/library/{library_id}/mediacover/{id}/{filename}",
            get(target_handler),
        )
}

async fn proxy_cover_handler(
    State(state): State<Arc<ServerState>>,
    MediaCoverAuth(principal): MediaCoverAuth,
    Path((token, filename)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    match serve_proxy_mediacover(&state.runtime, &principal, &token, &filename, &headers).await {
        Ok(resp) => resp,
        Err(err) => err.into_response(),
    }
}

async fn library_proxy_cover_handler(
    State(state): State<Arc<ServerState>>,
    MediaCoverAuth(principal): MediaCoverAuth,
    Path((library_id, token, filename)): Path<(i64, String, String)>,
    headers: HeaderMap,
) -> Response {
    if library_id <= 0 {
        return StatusCode::NOT_FOUND.into_response();
    }
    if state
        .runtime
        .libraries
        .get(LibraryId::new(library_id))
        .await
        .is_err()
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    match serve_proxy_mediacover(&state.runtime, &principal, &token, &filename, &headers).await {
        Ok(resp) => resp,
        Err(err) => err.into_response(),
    }
}

/// Returns the combined root and scoped `/MediaCover/*` and `/MediaCoverProxy/*` alias router
/// guarded by `security_audit_middleware`.
pub(super) fn mediacover_routes(state: Arc<ServerState>) -> Router<Arc<ServerState>> {
    Router::new()
        .nest("/MediaCover", fixed_scope_mediacover_router(ArrScope::Unified))
        .nest("/mediacover", fixed_scope_mediacover_router(ArrScope::Unified))
        .nest(
            "/radarr/MediaCover",
            fixed_scope_mediacover_router(ArrScope::Radarr),
        )
        .nest(
            "/radarr/mediacover",
            fixed_scope_mediacover_router(ArrScope::Radarr),
        )
        .nest(
            "/sonarr/MediaCover",
            fixed_scope_mediacover_router(ArrScope::Sonarr),
        )
        .nest(
            "/sonarr/mediacover",
            fixed_scope_mediacover_router(ArrScope::Sonarr),
        )
        .route("/MediaCoverProxy/{token}/{filename}", get(proxy_cover_handler))
        .route("/mediacoverproxy/{token}/{filename}", get(proxy_cover_handler))
        .route(
            "/radarr/MediaCoverProxy/{token}/{filename}",
            get(proxy_cover_handler),
        )
        .route(
            "/radarr/mediacoverproxy/{token}/{filename}",
            get(proxy_cover_handler),
        )
        .route(
            "/sonarr/MediaCoverProxy/{token}/{filename}",
            get(proxy_cover_handler),
        )
        .route(
            "/sonarr/mediacoverproxy/{token}/{filename}",
            get(proxy_cover_handler),
        )
        .route(
            "/arr/library/{library_id}/MediaCoverProxy/{token}/{filename}",
            get(library_proxy_cover_handler),
        )
        .route(
            "/arr/library/{library_id}/mediacoverproxy/{token}/{filename}",
            get(library_proxy_cover_handler),
        )
        .merge(library_scope_mediacover_router())
        .layer(middleware::from_fn_with_state(
            state,
            security_audit_middleware,
        ))
}
