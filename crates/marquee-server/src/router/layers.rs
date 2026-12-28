//! Global Axum middleware layers: request-ID, redacted error envelopes, concurrency shedding,
//! panic recovery, and structured access logging.
//!
//! Owns `request_id_middleware`, `error_request_id_middleware`, `concurrency_load_shed_middleware`,
//! `handle_panic_response`, and `http_access_log_middleware`.
//! Does *not* own route tree assembly (`router`) or auth/CSRF middleware (`middleware`).
//! Invariants: strips query parameters from access logs; redacts secrets/URLs from plain-text
//! rejections and panic payloads; caps error-envelope rewriting at 64 KiB.

use std::sync::Arc;
use std::time::Instant;

use axum::{
    Json,
    extract::State,
    http::{HeaderName, HeaderValue, Request, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use tokio::sync::Semaphore;
use tracing::Instrument;
use uuid::Uuid;

use crate::error::ErrorEnvelope;

pub(super) static REQUEST_ID_HEADER: HeaderName = HeaderName::from_static("x-request-id");

fn is_valid_request_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

pub(super) async fn request_id_middleware(
    mut req: Request<axum::body::Body>,
    next: Next,
) -> Response {
    let request_id = req
        .headers()
        .get(&REQUEST_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| is_valid_request_id(s))
        .map(str::to_string)
        .unwrap_or_else(|| format!("req_{}", Uuid::new_v4().simple()));

    if let Ok(val) = HeaderValue::from_str(&request_id) {
        req.headers_mut().insert(REQUEST_ID_HEADER.clone(), val);
    }
    let mut res = next.run(req).await;
    if let Ok(val) = HeaderValue::from_str(&request_id) {
        res.headers_mut().insert(REQUEST_ID_HEADER.clone(), val);
    }
    res
}

fn error_code_for_status(status: StatusCode) -> &'static str {
    match status {
        StatusCode::BAD_REQUEST => "bad_request",
        StatusCode::UNAUTHORIZED => "unauthorized",
        StatusCode::FORBIDDEN => "forbidden",
        StatusCode::NOT_FOUND => "not_found",
        StatusCode::METHOD_NOT_ALLOWED => "method_not_allowed",
        StatusCode::REQUEST_TIMEOUT => "request_timeout",
        StatusCode::CONFLICT => "conflict",
        StatusCode::PAYLOAD_TOO_LARGE => "payload_too_large",
        StatusCode::UNSUPPORTED_MEDIA_TYPE => "unsupported_media_type",
        StatusCode::UNPROCESSABLE_ENTITY => "unprocessable_entity",
        StatusCode::TOO_MANY_REQUESTS => "rate_limited",
        StatusCode::SERVICE_UNAVAILABLE => "service_unavailable",
        _ if status.is_client_error() => "bad_request",
        _ => "internal_error",
    }
}

fn sanitize_plain_rejection_message(status: StatusCode, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return status
            .canonical_reason()
            .unwrap_or("Request failed")
            .to_string();
    }
    // Avoid exposing Rust primitive type names (e.g. `i32`, `i64`, `u64`) from Axum Path rejections.
    if trimmed.starts_with("Invalid URL:") {
        return "Invalid URL path parameter".to_string();
    }
    marquee_core::redact_secrets_in_text(&marquee_core::redact_urls_in_text(trimmed))
}

pub(super) async fn error_request_id_middleware(
    req: Request<axum::body::Body>,
    next: Next,
) -> Response {
    let is_head = req.method() == axum::http::Method::HEAD;
    let request_id = req
        .headers()
        .get(&REQUEST_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let res = next.run(req).await;
    let status = res.status();
    if !(status.is_client_error() || status.is_server_error()) {
        return res;
    }
    let content_type = res
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let is_json = content_type
        .as_deref()
        .is_some_and(|ct| ct.starts_with("application/json"));
    let is_plain_or_empty = content_type
        .as_deref()
        .is_none_or(|ct| ct.starts_with("text/plain"));

    if !is_json && !is_plain_or_empty {
        return res;
    }
    if res
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<usize>().ok())
        .is_some_and(|len| len > 64 * 1024)
    {
        return res;
    }

    if is_plain_or_empty {
        let (mut parts, body) = res.into_parts();
        let bytes = axum::body::to_bytes(body, 64 * 1024)
            .await
            .unwrap_or_default();
        let raw = String::from_utf8_lossy(&bytes);
        let message = sanitize_plain_rejection_message(status, &raw);
        parts.headers.remove(header::CONTENT_LENGTH);
        parts.headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        if is_head {
            return Response::from_parts(parts, axum::body::Body::empty());
        }
        let encoded = serde_json::to_vec(&ErrorEnvelope {
            error: message,
            code: error_code_for_status(status),
            request_id,
            details: None,
        })
        .unwrap_or_else(|_| b"{\"error\":\"Request failed\",\"code\":\"bad_request\"}".to_vec());
        return Response::from_parts(parts, axum::body::Body::from(encoded));
    }

    let Some(req_id) = request_id else {
        return res;
    };
    let (mut parts, body) = res.into_parts();
    if is_head {
        parts.headers.remove(header::CONTENT_LENGTH);
        return Response::from_parts(parts, axum::body::Body::empty());
    }
    let Ok(bytes) = axum::body::to_bytes(body, 64 * 1024).await else {
        parts.headers.remove(header::CONTENT_LENGTH);
        parts.headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        let fallback = serde_json::to_vec(&ErrorEnvelope {
            error: "Error response too large".to_string(),
            code: "internal_error",
            request_id: Some(req_id),
            details: None,
        })
        .unwrap_or_else(|_| {
            b"{\"error\":\"Error response too large\",\"code\":\"internal_error\"}".to_vec()
        });
        return Response::from_parts(parts, axum::body::Body::from(fallback));
    };
    if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(&bytes)
        && let Some(obj) = val.as_object_mut()
        && obj.contains_key("error")
        && obj.contains_key("code")
        && !obj.contains_key("request_id")
    {
        obj.insert("request_id".to_string(), serde_json::Value::String(req_id));
        if let Ok(encoded) = serde_json::to_vec(&val) {
            parts.headers.remove(header::CONTENT_LENGTH);
            return Response::from_parts(parts, axum::body::Body::from(encoded));
        }
    }
    Response::from_parts(parts, axum::body::Body::from(bytes))
}

pub(super) async fn concurrency_load_shed_middleware(
    State(semaphore): State<Arc<Semaphore>>,
    req: Request<axum::body::Body>,
    next: Next,
) -> Response {
    let Ok(permit) = semaphore.try_acquire_owned() else {
        let request_id = req
            .headers()
            .get(&REQUEST_ID_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        tracing::warn!(
            path = %marquee_core::redact_http_path_secrets(req.uri().path()),
            "shedding HTTP request because concurrency limit is saturated"
        );
        let mut res = (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ErrorEnvelope {
                error: "Server is temporarily overloaded; please retry shortly".to_string(),
                code: "service_unavailable",
                request_id,
                details: None,
            }),
        )
            .into_response();
        res.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("5"));
        return res;
    };
    let _permit = permit;
    next.run(req).await
}

/// Convert any unexpected handler panic into a redacted `500 Internal Server Error` JSON envelope
/// without leaking stack traces, secrets, or internal state to HTTP callers.
pub(super) fn handle_panic_response(err: Box<dyn std::any::Any + Send + 'static>) -> Response {
    let raw = if let Some(s) = err.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = err.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_string()
    };
    let redacted = marquee_core::redact_secrets_in_text(&marquee_core::redact_urls_in_text(&raw));
    tracing::error!(panic = %redacted, "HTTP handler panicked");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(ErrorEnvelope {
            error: "Internal server error".to_string(),
            code: "internal_error",
            request_id: None,
            details: None,
        }),
    )
        .into_response()
}

fn is_low_signal_http_path(path: &str) -> bool {
    if path == "/healthz"
        || path.ends_with("/healthz")
        || path == "/api/v1/health"
        || path.ends_with("/api/v1/health")
    {
        return true;
    }
    let is_api = path.starts_with("/api/")
        || path == "/api"
        || path.contains("/api/v1/")
        || path.contains("/api/v3/")
        || path.contains("/radarr/api")
        || path.contains("/sonarr/api")
        || path.contains("/arr/");
    !is_api
}

pub(super) async fn http_access_log_middleware(
    req: Request<axum::body::Body>,
    next: Next,
) -> Response {
    let req_id = req
        .headers()
        .get(&REQUEST_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-")
        .to_string();
    let raw_path = req.uri().path().to_string();
    let path = marquee_core::redact_http_path_secrets(&raw_path);
    let span = tracing::info_span!(
        "http_request",
        method = %req.method(),
        path = %path,
        request_id = %req_id,
        client_ip = tracing::field::Empty,
        user_id = tracing::field::Empty,
    );

    let started = Instant::now();
    let res = next.run(req).instrument(span.clone()).await;
    let latency_ms = started.elapsed().as_millis() as u64;
    let status = res.status();

    span.in_scope(|| {
        if status.is_server_error() {
            tracing::error!(status = status.as_u16(), latency_ms, "http response");
        } else if status.is_client_error() {
            tracing::warn!(status = status.as_u16(), latency_ms, "http response");
        } else if is_low_signal_http_path(&path) {
            tracing::debug!(status = status.as_u16(), latency_ms, "http response");
        } else {
            tracing::info!(status = status.as_u16(), latency_ms, "http response");
        }
    });

    res
}
