//! Native cached artwork HTTP routes (`/artwork/media/*`, `/artwork/collections/*`).
//!
//! Serves locally cached JPEG/PNG artwork with `ETag`/`304`, `Cache-Control`, and `nosniff` headers.
//! Does *not* own image fetching or disk storage (`marquee-core::artwork`).
//! Invariants: strictly `ReadDb`-only on HTTP `GET` (cache misses hand off to the background
//! worker); enforces `RequireLibraryView` before `Path`/`Query` extraction.

use std::sync::Arc;

use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use utoipa::IntoParams;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::ServedArtwork;
use marquee_domain::{ArtworkKind, ArtworkVariant};

use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{RequireLibraryView, ServerState};

#[derive(Debug, Deserialize, IntoParams)]
pub struct ArtworkQueryParams {
    /// Optional size variant (`250`/`500` for posters; `180`/`360` for fanart; `70` for banner; `full` default).
    pub size: Option<String>,
    /// Optional content-hash cache-buster (`?v=<12-hex-rev>`).
    pub v: Option<String>,
}

fn etag_matches(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .map(str::trim)
        .any(|tok| tok == "*" || tok == etag || tok.strip_prefix("W/") == Some(etag))
}

fn into_artwork_response(art: ServedArtwork, headers: &HeaderMap, rev_param: Option<&str>) -> Response {
    let immutable = rev_param
        .map(str::trim)
        .is_some_and(|v| !v.is_empty() && v.eq_ignore_ascii_case(&art.content_hash));
    let cache_control = if immutable {
        "private, max-age=31536000, immutable"
    } else {
        "private, max-age=3600, must-revalidate"
    };
    if etag_matches(headers, &art.etag) {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        if let Ok(val) = HeaderValue::from_str(&art.etag) {
            resp.headers_mut().insert(header::ETAG, val);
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
    if let Ok(val) = HeaderValue::from_str(&art.etag) {
        resp.headers_mut().insert(header::ETAG, val);
    }
    resp
}

#[utoipa::path(
    get,
    path = "/artwork/media/{id}/{kind}",
    tag = "Media",
    params(
        ("id" = i64, Path, description = "Canonical media item ID"),
        ("kind" = String, Path, description = "Artwork kind (`poster`, `fanart`, `banner`, or `clearlogo`)"),
        ArtworkQueryParams
    ),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Cached artwork image (JPEG or PNG)", content_type = "image/jpeg"),
        (status = 304, description = "Not modified"),
        (status = 400, description = "Invalid kind or size", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Artwork not available", body = ErrorEnvelope)
    )
)]
async fn get_media_artwork(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(_principal): RequireLibraryView,
    Path((id, kind_raw)): Path<(i64, String)>,
    headers: HeaderMap,
    Query(q): Query<ArtworkQueryParams>,
) -> Result<Response, ApiError> {
    if id <= 0 {
        return Err(ApiError::NotFound);
    }
    let kind: ArtworkKind = kind_raw
        .parse()
        .map_err(|_| ApiError::validation("kind", format!("Unsupported artwork kind '{kind_raw}'")))?;
    if !kind.is_supported() {
        return Err(ApiError::validation(
            "kind",
            format!("Artwork kind '{kind}' is not cached"),
        ));
    }
    let variant = ArtworkVariant::parse_query_size(kind, q.size.as_deref()).ok_or_else(|| {
        ApiError::validation("size", format!("Unsupported size for artwork kind '{kind}'"))
    })?;
    let Some(art) = state
        .runtime
        .artwork
        .serve_media_artwork(id, kind, variant)
        .await?
    else {
        return Err(ApiError::NotFound);
    };
    Ok(into_artwork_response(art, &headers, q.v.as_deref()))
}

#[utoipa::path(
    get,
    path = "/artwork/media/{id}/seasons/{season_number}/poster",
    tag = "Media",
    params(
        ("id" = i64, Path, description = "Canonical media item ID"),
        ("season_number" = i32, Path, description = "Season number (0+)", ),
        ArtworkQueryParams
    ),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Cached JPEG season poster", content_type = "image/jpeg"),
        (status = 304, description = "Not modified"),
        (status = 400, description = "Invalid size or season number", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Artwork not available", body = ErrorEnvelope)
    )
)]
async fn get_season_poster(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(_principal): RequireLibraryView,
    Path((id, season_number)): Path<(i64, i32)>,
    headers: HeaderMap,
    Query(q): Query<ArtworkQueryParams>,
) -> Result<Response, ApiError> {
    if id <= 0 || season_number < 0 {
        return Err(ApiError::NotFound);
    }
    let variant =
        ArtworkVariant::parse_query_size(ArtworkKind::Poster, q.size.as_deref()).ok_or_else(|| {
            ApiError::validation("size", "Unsupported size for season poster")
        })?;
    let Some(art) = state
        .runtime
        .artwork
        .serve_season_poster(id, season_number, variant)
        .await?
    else {
        return Err(ApiError::NotFound);
    };
    Ok(into_artwork_response(art, &headers, q.v.as_deref()))
}

#[utoipa::path(
    get,
    path = "/artwork/collections/{id}/{kind}",
    tag = "Media",
    params(
        ("id" = i64, Path, description = "Collection ID"),
        ("kind" = String, Path, description = "Artwork kind (`poster` or `fanart`)"),
        ArtworkQueryParams
    ),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Cached JPEG collection artwork", content_type = "image/jpeg"),
        (status = 304, description = "Not modified"),
        (status = 400, description = "Invalid kind or size", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Artwork not available", body = ErrorEnvelope)
    )
)]
async fn get_collection_artwork(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(_principal): RequireLibraryView,
    Path((id, kind_raw)): Path<(i64, String)>,
    headers: HeaderMap,
    Query(q): Query<ArtworkQueryParams>,
) -> Result<Response, ApiError> {
    if id <= 0 {
        return Err(ApiError::NotFound);
    }
    let kind: ArtworkKind = kind_raw
        .parse()
        .map_err(|_| ApiError::validation("kind", format!("Unsupported artwork kind '{kind_raw}'")))?;
    if !kind.is_collection_supported() {
        return Err(ApiError::validation(
            "kind",
            format!("Artwork kind '{kind}' is not supported for collections"),
        ));
    }
    let variant = ArtworkVariant::parse_query_size(kind, q.size.as_deref()).ok_or_else(|| {
        ApiError::validation("size", format!("Unsupported size for artwork kind '{kind}'"))
    })?;
    let Some(art) = state
        .runtime
        .artwork
        .serve_collection_artwork(id, kind, variant)
        .await?
    else {
        return Err(ApiError::NotFound);
    };
    Ok(into_artwork_response(art, &headers, q.v.as_deref()))
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(get_media_artwork))
        .routes(routes!(get_season_poster))
        .routes(routes!(get_collection_artwork))
}
