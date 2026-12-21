//! HTTP error types and structured `ErrorEnvelope` responses for `/api/v1/*`.
//!
//! Owns `ApiError` and its conversion from `marquee_core::CoreError` into JSON HTTP responses.
//! Invariants: redacts secrets from `ServiceUnavailable` and `Internal` errors before logging or
//! serializing, masks internal error details from clients, and emits `Retry-After: 60` on `429`.

use axum::{
    Json,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use marquee_core::CoreError;
use serde::Serialize;
use serde_json::{Value, json};
use utoipa::ToSchema;

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("{0}")]
    BadRequest(String),

    #[error("{message}")]
    Validation { message: String, details: Value },

    #[error("{0}")]
    Unauthorized(String),

    #[error("{0}")]
    Forbidden(String),

    #[error("not found")]
    NotFound,

    #[error("{0}")]
    Conflict(String),

    #[error("{0}")]
    TooManyRequests(String),

    #[error("service unavailable: {0}")]
    ServiceUnavailable(String),

    #[error("internal server error")]
    Internal(#[from] anyhow::Error),
}

impl ApiError {
    pub fn validation(field: impl Into<String>, message: impl Into<String>) -> Self {
        let field = field.into();
        let message = message.into();
        let details = json!({ "fields": { field: message } });
        Self::Validation { message, details }
    }
}

impl From<CoreError> for ApiError {
    fn from(err: CoreError) -> Self {
        match err {
            CoreError::Validation { message, field } => {
                let details = match field {
                    Some(f) => json!({ "fields": { f: message } }),
                    None => json!({}),
                };
                Self::Validation { message, details }
            }
            CoreError::BadRequest(msg) => Self::BadRequest(msg),
            CoreError::Unauthorized(msg) => Self::Unauthorized(msg),
            CoreError::Forbidden(msg) => Self::Forbidden(msg),
            CoreError::NotFound(_) => Self::NotFound,
            CoreError::Conflict(msg) => Self::Conflict(msg),
            CoreError::TooManyRequests(msg) => Self::TooManyRequests(msg),
            CoreError::External(msg) => Self::ServiceUnavailable(msg),
            CoreError::Internal(e) => Self::Internal(e),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ErrorEnvelope {
    pub error: String,
    pub code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code, message, details) = match self {
            Self::BadRequest(msg) => (StatusCode::BAD_REQUEST, "bad_request", msg, None),
            Self::Validation { message, details } => (
                StatusCode::BAD_REQUEST,
                "validation_error",
                message,
                Some(details),
            ),
            Self::Unauthorized(msg) => (StatusCode::UNAUTHORIZED, "unauthorized", msg, None),
            Self::Forbidden(msg) => (StatusCode::FORBIDDEN, "forbidden", msg, None),
            Self::NotFound => (
                StatusCode::NOT_FOUND,
                "not_found",
                "The requested resource was not found".to_string(),
                None,
            ),
            Self::Conflict(msg) => (StatusCode::CONFLICT, "conflict", msg, None),
            Self::TooManyRequests(msg) => {
                (StatusCode::TOO_MANY_REQUESTS, "rate_limited", msg, None)
            }
            Self::ServiceUnavailable(msg) => {
                let safe = marquee_core::redact_secrets_in_text(&msg);
                tracing::warn!(error = %safe, "service unavailable");
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "service_unavailable",
                    safe,
                    None,
                )
            }
            Self::Internal(err) => {
                let safe = marquee_core::redact_secrets_in_text(&format!("{err:?}"));
                tracing::error!(error = %safe, "internal server error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    "An internal server error occurred".to_string(),
                    None,
                )
            }
        };

        let mut res = (
            status,
            Json(ErrorEnvelope {
                error: message,
                code,
                request_id: None,
                details,
            }),
        )
            .into_response();
        if status == StatusCode::TOO_MANY_REQUESTS {
            res.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
        }
        res
    }
}
