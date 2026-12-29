//! Arr v3 `MediaCover` image serving handlers and local `?lastWrite=` URL builders.
//!
//! Owns `serve_scoped_mediacover`, `serve_collection_mediacover`, `get_mediacover`,
//! `get_collection_mediacover`, `arr_scope_prefix`, `arr_target_images_json`, and
//! `arr_collection_images_json`. Does *not* own disk I/O or artwork fetching
//! (`marquee-core::artwork`).
//! Invariants: strictly enforces `library.view`, `ArrScope` isolation (`404` on cross-scope IDs),
//! strict filename allowlist parsing, and read-only `If-None-Match` / `304` caching headers.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use marquee_core::{AppRuntime, ServedArtwork};
use marquee_domain::{
    CollectionId, MediaType, ParsedMediaCoverFilename, VersionTargetId,
    dotnet_ticks_from_unix_millis, parse_collection_cover_filename, parse_mediacover_filename,
};

use crate::{ArrError, ArrQuery, ArrScope, ArrScopeExt};

/// Extracts the normalized subpath prefix (e.g. `"/marquee"` or `""`) from `PUBLIC_URL`.
pub(crate) fn extract_public_base_path(public_url: &str) -> String {
    let trimmed = public_url.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let path = url::Url::parse(trimmed)
        .map(|u| u.path().to_string())
        .unwrap_or_else(|_| String::new());
    let cleaned = path.trim_matches('/');
    if cleaned.is_empty() || cleaned.contains("//") {
        String::new()
    } else {
        format!("/{cleaned}")
    }
}

/// Canonical Arr v3 mount prefix for the active scope (matches `/api/v3/system/status` `urlBase`).
pub(crate) fn arr_scope_prefix_with_base(scope: ArrScope, base_path: &str) -> String {
    let clean_base = base_path.trim_end_matches('/');
    let scope_part = match scope {
        ArrScope::Unified => String::new(),
        ArrScope::Radarr => "/radarr".to_string(),
        ArrScope::Sonarr => "/sonarr".to_string(),
        ArrScope::Library(lib_id) => format!("/arr/library/{}", lib_id.as_i64()),
    };
    format!("{clean_base}{scope_part}")
}

/// Builds Arr v3 `images[]` entries for a catalog `version_target` (movie or series).
/// Emits `{base}{scope}/MediaCover/{target_id}/{cover}.{ext}?lastWrite={ticks}` when local
/// caching is enabled, preserving `remoteUrl` for upstream parity.
#[allow(clippy::too_many_arguments)]
pub(crate) fn arr_target_images_json(
    scope: ArrScope,
    base_path: &str,
    cache_enabled: bool,
    target_id: i64,
    poster_url: Option<&str>,
    backdrop_url: Option<&str>,
    banner_url: Option<&str>,
    clearlogo_url: Option<&str>,
    last_write_utc: DateTime<Utc>,
) -> Vec<Value> {
    let prefix = arr_scope_prefix_with_base(scope, base_path);
    let ticks = dotnet_ticks_from_unix_millis(last_write_utc.timestamp_millis());
    let mut images = Vec::new();
    for (cover_type, url_opt, filename) in [
        ("poster", poster_url, "poster.jpg"),
        ("fanart", backdrop_url, "fanart.jpg"),
        ("banner", banner_url, "banner.jpg"),
        ("clearlogo", clearlogo_url, "clearlogo.png"),
    ] {
        if let Some(u) = url_opt.map(str::trim).filter(|s| !s.is_empty()) {
            let local_url = if cache_enabled {
                format!("{prefix}/MediaCover/{target_id}/{filename}?lastWrite={ticks}")
            } else {
                u.to_string()
            };
            images.push(json!({
                "coverType": cover_type,
                "remoteUrl": u,
                "url": local_url,
            }));
        }
    }
    images
}

/// Builds Arr v3 `images[]` entries for unadded lookup previews, signing allowlisted CDN URLs
/// into `{base}{scope}/MediaCoverProxy/{token}/{filename}` when local artwork caching is enabled.
pub(crate) fn arr_lookup_images_json(
    runtime: &AppRuntime,
    scope: ArrScope,
    base_path: &str,
    cache_enabled: bool,
    poster_url: Option<&str>,
    backdrop_url: Option<&str>,
) -> Vec<Value> {
    let prefix = arr_scope_prefix_with_base(scope, base_path);
    let mut images = Vec::new();
    for (cover_type, url_opt, filename) in [
        ("poster", poster_url, "poster.jpg"),
        ("fanart", backdrop_url, "fanart.jpg"),
    ] {
        if let Some(u) = url_opt.map(str::trim).filter(|s| !s.is_empty()) {
            let local_url = if cache_enabled
                && let Some(token) = runtime.artwork.sign_proxy_token(u, filename)
            {
                format!("{prefix}/MediaCoverProxy/{token}/{filename}")
            } else {
                u.to_string()
            };
            images.push(json!({
                "coverType": cover_type,
                "remoteUrl": u,
                "url": local_url,
            }));
        }
    }
    images
}

/// Builds Arr v3 season `images[]` entry when a season poster URL is present.
pub(crate) fn arr_season_images_json(
    scope: ArrScope,
    base_path: &str,
    cache_enabled: bool,
    target_id: i64,
    season_number: i32,
    poster_url: Option<&str>,
    last_write_utc: DateTime<Utc>,
) -> Option<Vec<Value>> {
    let u = poster_url.map(str::trim).filter(|s| !s.is_empty())?;
    let prefix = arr_scope_prefix_with_base(scope, base_path);
    let ticks = dotnet_ticks_from_unix_millis(last_write_utc.timestamp_millis());
    let local_url = if cache_enabled {
        format!("{prefix}/MediaCover/{target_id}/season-{season_number}-poster.jpg?lastWrite={ticks}")
    } else {
        u.to_string()
    };
    Some(vec![json!({
        "coverType": "poster",
        "remoteUrl": u,
        "url": local_url,
    })])
}

/// Builds Arr v3 `images[]` entries for a movie collection.
pub(crate) fn arr_collection_images_json(
    scope: ArrScope,
    base_path: &str,
    cache_enabled: bool,
    collection_id: i64,
    poster_url: Option<&str>,
    backdrop_url: Option<&str>,
    last_write_utc: DateTime<Utc>,
) -> Vec<Value> {
    let prefix = arr_scope_prefix_with_base(scope, base_path);
    let ticks = dotnet_ticks_from_unix_millis(last_write_utc.timestamp_millis());
    let mut images = Vec::new();
    if let Some(u) = poster_url.map(str::trim).filter(|s| !s.is_empty()) {
        let local_url = if cache_enabled {
            format!("{prefix}/MediaCover/Collection/{collection_id}/poster.jpg?lastWrite={ticks}")
        } else {
            u.to_string()
        };
        images.push(json!({
            "coverType": "poster",
            "remoteUrl": u,
            "url": local_url,
        }));
    }
    if let Some(u) = backdrop_url.map(str::trim).filter(|s| !s.is_empty()) {
        let local_url = if cache_enabled {
            format!("{prefix}/MediaCover/Collection/{collection_id}/fanart.jpg?lastWrite={ticks}")
        } else {
            u.to_string()
        };
        images.push(json!({
            "coverType": "fanart",
            "remoteUrl": u,
            "url": local_url,
        }));
    }
    images
}

/// Returns `true` when any comma-separated `If-None-Match` token matches `etag`.
fn etag_matches(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .map(str::trim)
        .any(|tok| tok == "*" || tok == etag || tok.strip_prefix("W/") == Some(etag))
}

fn build_artwork_response_with_cache_control(
    art: ServedArtwork,
    headers: &HeaderMap,
    cache_control: &'static str,
) -> Response {
    if etag_matches(headers, &art.etag) {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        if let Ok(etag_val) = HeaderValue::from_str(&art.etag) {
            resp.headers_mut().insert(header::ETAG, etag_val);
        }
        resp.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static(cache_control));
        return resp;
    }

    let mut resp = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, art.content_type)
        .header(header::CACHE_CONTROL, cache_control)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CONTENT_DISPOSITION, "inline")
        .header("cross-origin-resource-policy", "same-origin")
        .body(Body::from(art.bytes))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    if let Ok(etag_val) = HeaderValue::from_str(&art.etag) {
        resp.headers_mut().insert(header::ETAG, etag_val);
    }
    resp
}

fn build_artwork_response(
    art: ServedArtwork,
    headers: &HeaderMap,
    last_write: Option<&str>,
) -> Response {
    let expected_ticks = dotnet_ticks_from_unix_millis(art.updated_at.timestamp_millis());
    let matches_ticks = last_write
        .map(str::trim)
        .and_then(|s| s.parse::<i64>().ok())
        .is_some_and(|ticks| ticks == expected_ticks);
    let cache_control = if matches_ticks {
        "private, max-age=31536000, immutable"
    } else {
        "private, max-age=3600, must-revalidate"
    };
    build_artwork_response_with_cache_control(art, headers, cache_control)
}

/// Shared scope-enforcing handler for both `/api/v3/mediacover/{id}/{filename}` and root
/// `/MediaCover/{id}/{filename}` aliases across all 4 Arr scopes.
pub async fn serve_scoped_mediacover(
    runtime: &AppRuntime,
    scope: ArrScope,
    principal: &marquee_core::AuthPrincipal,
    target_id: i64,
    filename: &str,
    headers: &HeaderMap,
    last_write: Option<&str>,
) -> Result<Response, ArrError> {
    principal.require_permission("library.view")?;
    if target_id <= 0 {
        return Err(ArrError::not_found("Artwork not found"));
    }
    let Some(parsed) = parse_mediacover_filename(filename) else {
        return Err(ArrError::not_found("Artwork not found"));
    };
    let Some((media_item_id, library_id, media_type)) = runtime
        .targets
        .get_target_scope_info(VersionTargetId::new(target_id))
        .await?
    else {
        return Err(ArrError::not_found("Artwork not found"));
    };
    if !scope.allows_library(library_id, media_type) {
        return Err(ArrError::not_found("Artwork not found"));
    }

    let served = match parsed {
        ParsedMediaCoverFilename::Media { kind, variant } => {
            runtime
                .artwork
                .serve_media_artwork(media_item_id.as_i64(), kind, variant)
                .await?
        }
        ParsedMediaCoverFilename::SeasonPoster {
            season_number,
            variant,
        } => {
            runtime
                .artwork
                .serve_season_poster(media_item_id.as_i64(), season_number, variant)
                .await?
        }
    };
    let Some(art) = served else {
        return Err(ArrError::not_found("Artwork not found"));
    };
    Ok(build_artwork_response(art, headers, last_write))
}

/// Shared scope-enforcing handler for both `/api/v3/mediacover/collection/{id}/{filename}` and
/// root `/MediaCover/Collection/{id}/{filename}` aliases.
pub async fn serve_collection_mediacover(
    runtime: &AppRuntime,
    scope: ArrScope,
    principal: &marquee_core::AuthPrincipal,
    collection_id: i64,
    filename: &str,
    headers: &HeaderMap,
    last_write: Option<&str>,
) -> Result<Response, ArrError> {
    principal.require_permission("library.view")?;
    if collection_id <= 0 || !scope.allows_media_type(MediaType::Movie) {
        return Err(ArrError::not_found("Artwork not found"));
    }
    if let ArrScope::Library(lib_id) = scope {
        let lib = runtime.libraries.get(lib_id).await?;
        if lib.media_type != MediaType::Movie
            || !runtime
                .catalog
                .collection_visible_in_library(CollectionId::new(collection_id), lib_id)
                .await?
        {
            return Err(ArrError::not_found("Artwork not found"));
        }
    }
    let Some((kind, variant)) = parse_collection_cover_filename(filename) else {
        return Err(ArrError::not_found("Artwork not found"));
    };
    let Some(art) = runtime
        .artwork
        .serve_collection_artwork(collection_id, kind, variant)
        .await?
    else {
        return Err(ArrError::not_found("Artwork not found"));
    };
    Ok(build_artwork_response(art, headers, last_write))
}

/// `GET /api/v3/mediacover/{id}/{filename}`
pub async fn get_mediacover(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    crate::ArrRequireLibraryView(principal): crate::ArrRequireLibraryView,
    crate::ArrMediaCoverPath { id, filename }: crate::ArrMediaCoverPath,
    headers: HeaderMap,
    query: ArrQuery,
) -> Result<Response, ArrError> {
    serve_scoped_mediacover(
        &runtime,
        scope,
        &principal,
        id,
        &filename,
        &headers,
        query.get_non_empty_str("lastWrite"),
    )
    .await
}

/// `GET /api/v3/mediacover/collection/{id}/{filename}`
pub async fn get_collection_mediacover(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    crate::ArrRequireLibraryView(principal): crate::ArrRequireLibraryView,
    crate::ArrMediaCoverPath { id, filename }: crate::ArrMediaCoverPath,
    headers: HeaderMap,
    query: ArrQuery,
) -> Result<Response, ArrError> {
    serve_collection_mediacover(
        &runtime,
        scope,
        &principal,
        id,
        &filename,
        &headers,
        query.get_non_empty_str("lastWrite"),
    )
    .await
}

/// Shared handler for authenticated, HMAC-signed, CDN-allowlisted `/MediaCoverProxy/*` routes.
pub async fn serve_proxy_mediacover(
    runtime: &AppRuntime,
    principal: &marquee_core::AuthPrincipal,
    token: &str,
    filename: &str,
    headers: &HeaderMap,
) -> Result<Response, ArrError> {
    principal.require_permission("library.view")?;
    let actor_key = principal.user_id.to_string();
    let art = match runtime
        .artwork
        .serve_proxy_artwork(token, filename, &actor_key)
        .await
    {
        Ok(Some(art)) => art,
        Ok(None) => return Err(ArrError::not_found("Artwork not found")),
        Err(marquee_core::CoreError::TooManyRequests(msg)) => {
            let mut res =
                ArrError::from(marquee_core::CoreError::TooManyRequests(msg)).into_response();
            // Tag authenticated proxy 429s so security_audit_middleware does not mis-audit
            // them as unauthenticated brute-force `security.api_key_rate_limited`.
            res.extensions_mut().insert(principal.clone());
            return Ok(res);
        }
        Err(err) => return Err(ArrError::from(err)),
    };
    Ok(build_artwork_response_with_cache_control(
        art,
        headers,
        "private, max-age=86400",
    ))
}

/// `GET /api/v3/mediacoverproxy/{token}/{filename}`
pub async fn get_mediacover_proxy(
    State(runtime): State<Arc<AppRuntime>>,
    crate::ArrRequireLibraryView(principal): crate::ArrRequireLibraryView,
    crate::ArrProxyCoverPath { token, filename }: crate::ArrProxyCoverPath,
    headers: HeaderMap,
) -> Result<Response, ArrError> {
    serve_proxy_mediacover(&runtime, &principal, &token, &filename, &headers).await
}

/// Helper used by `marquee-arr-v3` route handlers to check whether cached artwork URLs should be
/// emitted in `images[]` responses.
pub(crate) async fn mediacover_cache_enabled(runtime: &AppRuntime) -> bool {
    runtime.artwork.is_cache_enabled().await
}

/// Resolves the configured `PUBLIC_URL` subpath prefix (e.g. `"/marquee"` or `""`).
pub(crate) async fn mediacover_base_path(runtime: &AppRuntime) -> String {
    runtime
        .settings
        .get_general()
        .await
        .map(|g| extract_public_base_path(&g.public_url))
        .unwrap_or_default()
}

/// Loads a request-scoped [`super::MediaCoverCtx`] including subpath prefix and cache state.
pub(crate) async fn load_mediacover_ctx(
    runtime: &AppRuntime,
    scope: ArrScope,
) -> super::MediaCoverCtx {
    let ruleset = runtime.quality.compiled_ruleset().await.ok();
    super::MediaCoverCtx {
        scope,
        base_path: mediacover_base_path(runtime).await,
        cache_enabled: mediacover_cache_enabled(runtime).await,
        season_posters_enabled: runtime.artwork.is_season_posters_enabled().await,
        ruleset,
    }
}
