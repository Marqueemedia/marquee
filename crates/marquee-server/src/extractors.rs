//! Custom Axum request extractors enforcing stricter JSON contract validation.
//!
//! Owns [`JsonObject`], which rejects non-object JSON payloads (such as `[]` or scalars) that
//! `serde` would otherwise accept when every field on a struct carries `#[serde(default)]`.
//! Does *not* own authentication or session extractors (`middleware.rs`).

use axum::{
    Json,
    extract::{FromRequest, Request, rejection::JsonRejection},
    response::{IntoResponse, Response},
};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::error::ApiError;

/// Extracts a JSON request body that must be a JSON object (`{ ... }`), then deserializes `T`.
///
/// Prevents `serde`'s sequence fallback from accepting `[]` on structs whose fields all have
/// `#[serde(default)]` (which would otherwise silently reset settings payloads to defaults).
#[derive(Debug, Clone, Copy, Default)]
pub struct JsonObject<T>(pub T);

impl<S, T> FromRequest<S> for JsonObject<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = Response;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let Json(value) = match Json::<Value>::from_request(req, state).await {
            Ok(v) => v,
            Err(rej @ JsonRejection::MissingJsonContentType(_)) => return Err(rej.into_response()),
            Err(rej) => return Err(ApiError::BadRequest(rej.body_text()).into_response()),
        };

        if !value.is_object() {
            return Err(
                ApiError::BadRequest("Request body must be a JSON object".to_string())
                    .into_response(),
            );
        }

        serde_json::from_value::<T>(value)
            .map(Self)
            .map_err(|err| {
                ApiError::BadRequest(format!("Failed to deserialize the JSON body: {err}"))
                    .into_response()
            })
    }
}
