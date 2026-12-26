//! Core catalog media item upserts, manual edits, and batch IMDb rating updates.
//!
//! Owns `validate_opt_image_url` and submodule wiring for `upsert` and `mutations`.
//! Does *not* own read-only catalog queries (`catalog::media_queries`) or remote refreshes (`catalog::refresh`).
//! Invariant: upserts acquire sorted PG advisory locks on external ID keys to prevent duplicates.

mod mutations;
mod upsert;

#[cfg(test)]
mod tests;


use crate::catalog::validation::MAX_IMAGE_URL_CHARS;
use crate::error::CoreError;


pub(super) fn validate_opt_image_url(
    raw: Option<String>,
    field: &'static str,
) -> Result<Option<String>, CoreError> {
    let Some(s) = raw else {
        return Ok(None);
    };
    if s.chars().any(char::is_control) {
        return Err(CoreError::validation(
            format!("{field} must not contain control characters"),
            Some(field),
        ));
    }
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > MAX_IMAGE_URL_CHARS {
        return Err(CoreError::validation(
            format!("{field} must not exceed {MAX_IMAGE_URL_CHARS} characters"),
            Some(field),
        ));
    }
    let parsed = url::Url::parse(trimmed).map_err(|_| {
        CoreError::validation(
            format!("{field} must be a valid http:// or https:// URL"),
            Some(field),
        )
    })?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(CoreError::validation(
            format!("{field} must use http:// or https:// with a valid host"),
            Some(field),
        ));
    }
    Ok(Some(trimmed.to_string()))
}

