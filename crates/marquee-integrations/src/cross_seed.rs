//! Cross-Seed outbound webhook adapter.
//!
//! Owns [`send_cross_seed_webhook`] so `marquee-core` dispatches Cross-Seed post-import webhooks
//! without depending directly on `reqwest`.
//!
//! # Protocol Quirks & Invariants
//! - Sends `POST <webhook_url>` with optional `X-Api-Key` header (never `?apikey=` in query string).
//! - Uses `HttpClientFactory::get_or_build_no_redirects` + `validate_base_url` SSRF check and a
//!   10-second per-request timeout, honoring `CancellationToken`.

use std::time::Duration;

use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::http::{
    HttpClientFactory, is_ssrf_blocked_error, redact_urls_in_text, validate_base_url,
};
use crate::resilience::ClassifiedHttpError;

/// Sends a Cross-Seed webhook notification (`POST {webhook_url}`) with optional `X-Api-Key` header.
pub async fn send_cross_seed_webhook(
    http: &HttpClientFactory,
    webhook_url: &str,
    api_key: Option<&str>,
    allow_insecure_tls: bool,
    body: &Value,
    cancel: &CancellationToken,
) -> Result<(), ClassifiedHttpError> {
    if cancel.is_cancelled() {
        return Err(ClassifiedHttpError::transient(
            "Cross-Seed dispatch cancelled",
            None,
        ));
    }

    let validated_url = validate_base_url(webhook_url, "").map_err(|e| {
        ClassifiedHttpError::permanent(format!("Cross-Seed webhook URL blocked by SSRF policy: {e}"))
    })?;

    let client = http
        .get_or_build_no_redirects(allow_insecure_tls, None)
        .await
        .map_err(|e| {
            ClassifiedHttpError::transient(
                format!("Failed building Cross-Seed HTTP client: {e}"),
                None,
            )
        })?;

    let mut req = client
        .post(&validated_url)
        .timeout(Duration::from_secs(10))
        .json(body);
    if let Some(key) = api_key.map(str::trim).filter(|s| !s.is_empty()) {
        req = req.header("X-Api-Key", key);
    }

    let send_res = tokio::select! {
        _ = cancel.cancelled() => {
            return Err(ClassifiedHttpError::transient("Cross-Seed dispatch cancelled", None));
        }
        r = req.send() => r,
    };

    let res = send_res.map_err(|e| {
        let clean = e.without_url();
        let msg = format!(
            "Cross-Seed webhook request failed: {}",
            redact_urls_in_text(&clean.to_string())
        );
        if is_ssrf_blocked_error(&clean) {
            ClassifiedHttpError::permanent(msg)
        } else {
            ClassifiedHttpError::transient(msg, None)
        }
    })?;

    if !res.status().is_success() {
        let status = res.status();
        return Err(ClassifiedHttpError::from_status_and_headers(
            status,
            res.headers(),
            format!("Cross-Seed webhook returned HTTP {status}"),
        ));
    }

    Ok(())
}
