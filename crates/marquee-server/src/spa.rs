//! Embedded single-page application serving for the Vue frontend (`ui/dist/`).
//!
//! - Hashed Vite bundles under `/assets/*` are served with immutable long-lived caching.
//! - `index.html` (and every SPA deep link) is served with `no-cache` and a `<base href>`
//!   injected from `PUBLIC_URL`, so subpath reverse-proxy installs resolve relative assets
//!   and the router base correctly.
//! - `/api/*`, `/arr/*`, `/radarr/api*`, and `/sonarr/api*` never fall back to the SPA.
//!
//! Does *not* own API routing (`router/`), proxy configuration (`proxy/`), or auth middleware.

use std::borrow::Cow;

use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use rust_embed::RustEmbed;

use crate::error::ApiError;
use crate::proxy::ProxyConfigHandle;

#[derive(RustEmbed)]
#[folder = "../../ui/dist"]
#[allow_missing = true]
struct UiAssets;

const IMMUTABLE_CACHE: &str = "public, max-age=31536000, immutable";
const NO_CACHE: &str = "no-cache";

const MISSING_UI_HTML: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Marquee</title></head><body><h1>Marquee</h1><p>The web UI bundle is not embedded in this build. Run <code>npm --prefix ui run build</code> and rebuild <code>marquee-server</code>.</p></body></html>";

/// Returns true when a path belongs to an API surface that must never return the SPA shell.
fn is_api_path(path: &str) -> bool {
    let p = path.trim_start_matches('/').to_ascii_lowercase();
    p == "api"
        || p.starts_with("api/")
        || p == "arr"
        || p.starts_with("arr/")
        || p.starts_with("radarr/api")
        || p.starts_with("sonarr/api")
        || p == "mediacover"
        || p.starts_with("mediacover/")
        || p == "mediacoverproxy"
        || p.starts_with("mediacoverproxy/")
        || p.starts_with("radarr/mediacover")
        || p.starts_with("sonarr/mediacover")
        || p == "ping"
        || p == "radarr/ping"
        || p == "sonarr/ping"
        || p == "signalr"
        || p.starts_with("signalr/")
        || p.starts_with("radarr/signalr/")
        || p.starts_with("sonarr/signalr/")
        || p.starts_with("feed/calendar/")
        || p.starts_with("radarr/feed/")
        || p.starts_with("sonarr/feed/")
        || p == "initialize.json"
        || p == "radarr/initialize.json"
        || p == "sonarr/initialize.json"
        || p == "healthz"
}

fn html_attr_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Injects `<base href="{base_path}/">` right after `<head>` so relative Vite asset URLs
/// (`./assets/*`) and the client router resolve under the configured `PUBLIC_URL` subpath.
pub fn inject_base_path(index_html: &str, base_path: &str) -> String {
    let trimmed = base_path.trim().trim_matches('/');
    // Guard against protocol-relative `<base href="//...">` even if called with raw input.
    let href = if trimmed.is_empty() || trimmed.contains("//") {
        "/".to_string()
    } else {
        format!("/{trimmed}/")
    };
    let tag = format!("<base href=\"{}\" />", html_attr_escape(&href));
    if let Some(pos) = index_html.find("<head>") {
        let insert_at = pos + "<head>".len();
        let mut out = String::with_capacity(index_html.len() + tag.len() + 4);
        out.push_str(&index_html[..insert_at]);
        out.push_str("\n    ");
        out.push_str(&tag);
        out.push_str(&index_html[insert_at..]);
        out
    } else {
        format!("{tag}{index_html}")
    }
}

fn index_response(base_path: &str, head_only: bool) -> Response {
    let html = match UiAssets::get("index.html") {
        Some(file) => inject_base_path(&String::from_utf8_lossy(&file.data), base_path),
        None => MISSING_UI_HTML.to_string(),
    };
    let body = if head_only { Body::empty() } else { Body::from(html) };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, NO_CACHE)
        .body(body)
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Compare an `If-None-Match` header against a strong entity tag (`"..."`),
/// supporting `*`, comma-separated tag lists, and weak `W/` validators per RFC 9110 §13.1.2.
fn etag_matches(if_none_match: &str, etag: &str) -> bool {
    let target = etag.trim().strip_prefix("W/").unwrap_or(etag.trim());
    for candidate in if_none_match.split(',') {
        let trimmed = candidate.trim();
        if trimmed == "*" {
            return true;
        }
        let normalized = trimmed.strip_prefix("W/").unwrap_or(trimmed);
        if normalized == target {
            return true;
        }
    }
    false
}

fn asset_response(
    path: &str,
    data: Cow<'static, [u8]>,
    etag: String,
    if_none_match: Option<&str>,
    head_only: bool,
) -> Response {
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    let cache = if path.starts_with("assets/") {
        IMMUTABLE_CACHE
    } else {
        NO_CACHE
    };
    if if_none_match.is_some_and(|header_val| etag_matches(header_val, &etag)) {
        let mut builder = Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .header(header::CACHE_CONTROL, cache);
        if let Ok(val) = HeaderValue::from_str(&etag) {
            builder = builder.header(header::ETAG, val);
        }
        return builder
            .body(Body::empty())
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
    let body = if head_only { Body::empty() } else { Body::from(data) };
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime.as_ref())
        .header(header::CACHE_CONTROL, cache);
    if let Ok(val) = HeaderValue::from_str(&etag) {
        builder = builder.header(header::ETAG, val);
    }
    builder
        .body(body)
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Router fallback serving embedded UI files and SPA deep links.
pub async fn spa_fallback(
    proxy_handle: ProxyConfigHandle,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let proxy = proxy_handle.snapshot();
    let path = uri.path();
    if is_api_path(path) {
        return ApiError::NotFound.into_response();
    }
    if method != Method::GET && method != Method::HEAD {
        return StatusCode::NOT_FOUND.into_response();
    }
    let head_only = method == Method::HEAD;
    let rel = path.trim_start_matches('/');
    let mounted_base_path = proxy.mounted_base_path.as_str();

    if rel.is_empty() || rel == "index.html" {
        return index_response(mounted_base_path, head_only);
    }

    if !rel.contains("..")
        && let Some(file) = UiAssets::get(rel)
    {
        let hash = file.metadata.sha256_hash();
        let etag = format!(
            "\"{}\"",
            hash.iter().take(16).map(|b| format!("{b:02x}")).collect::<String>()
        );
        let if_none_match = headers
            .get(header::IF_NONE_MATCH)
            .and_then(|v| v.to_str().ok());
        return asset_response(rel, file.data, etag, if_none_match, head_only);
    }

    // Missing hashed bundles must 404 instead of returning HTML (prevents MIME confusion).
    if rel.starts_with("assets/") {
        return StatusCode::NOT_FOUND.into_response();
    }

    index_response(mounted_base_path, head_only)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_paths_never_fall_back() {
        assert!(is_api_path("/api/v1/unknown"));
        assert!(is_api_path("/api"));
        assert!(is_api_path("/arr/library/1/api/v3/movie"));
        assert!(is_api_path("/radarr/api/v3/x"));
        assert!(is_api_path("/sonarr/api"));
        assert!(is_api_path("/MediaCover/bad"));
        assert!(is_api_path("/MediaCoverProxy/bad"));
        assert!(is_api_path("/radarr/MediaCover/bad"));
        assert!(is_api_path("/sonarr/mediacover/bad"));
        assert!(!is_api_path("/library/3"));
        assert!(!is_api_path("/apiary"));
        assert!(!is_api_path("/settings/general"));
    }

    #[test]
    fn base_path_is_injected_and_escaped() {
        let html = "<!doctype html><html><head><title>x</title></head></html>";
        let root = inject_base_path(html, "");
        assert!(root.contains("<base href=\"/\" />"));
        let sub = inject_base_path(html, "/marquee");
        assert!(sub.contains("<base href=\"/marquee/\" />"));
        let hostile = inject_base_path(html, "/a\"><script>");
        assert!(!hostile.contains("<script>"));
        assert!(hostile.contains("&quot;&gt;&lt;script&gt;"));
    }

    #[test]
    fn etag_matching_returns_304_for_strong_weak_and_wildcard_headers() {
        let etag = "\"0123456789abcdef\"";
        assert!(etag_matches("\"0123456789abcdef\"", etag));
        assert!(etag_matches("W/\"0123456789abcdef\"", etag));
        assert!(etag_matches("\"other\", \"0123456789abcdef\"", etag));
        assert!(etag_matches("*", etag));
        assert!(!etag_matches("\"different\"", etag));

        let not_mod = asset_response(
            "assets/app.js",
            Cow::Borrowed(b"console.log(1);"),
            etag.to_string(),
            Some("W/\"0123456789abcdef\""),
            false,
        );
        assert_eq!(not_mod.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(
            not_mod
                .headers()
                .get(header::ETAG)
                .and_then(|v| v.to_str().ok()),
            Some(etag)
        );
        assert_eq!(
            not_mod
                .headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some(IMMUTABLE_CACHE)
        );

        let fresh = asset_response(
            "assets/app.js",
            Cow::Borrowed(b"console.log(1);"),
            etag.to_string(),
            Some("\"stale\""),
            false,
        );
        assert_eq!(fresh.status(), StatusCode::OK);
    }
}
