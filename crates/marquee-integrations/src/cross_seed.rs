//! Cross-Seed outbound webhook adapter.
//!
//! Owns [`send_cross_seed_webhook`] so `marquee-core` dispatches Cross-Seed post-import webhooks
//! without depending directly on `reqwest`.
//!
//! # Protocol Quirks & Invariants
//! - Sends `POST <webhook_url>` with optional `X-Api-Key` header (never `?apikey=` in query string).
//! - Uses `HttpClientFactory::get_or_build_no_redirects` + `validate_base_url` SSRF check and a
//!   10-second per-request timeout, honoring `CancellationToken`.
//! - Validates `X-Api-Key` header bytes upfront as a permanent error and wraps it in `SecretString`.

use std::time::Duration;

use reqwest::header::HeaderValue;
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::http::{
    HttpClientFactory, is_ssrf_blocked_error, redact_secrets_in_text, validate_base_url,
};
use crate::resilience::ClassifiedHttpError;

/// Sends a Cross-Seed webhook notification (`POST {webhook_url}`) with optional `X-Api-Key` header.
pub async fn send_cross_seed_webhook(
    http: &HttpClientFactory,
    webhook_url: &str,
    api_key: Option<&SecretString>,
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

    let header_key = match api_key
        .map(|s| s.expose_secret().trim())
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(HeaderValue::from_str(raw).map_err(|_| {
            ClassifiedHttpError::permanent("Cross-Seed API key contains invalid HTTP header bytes")
        })?),
        None => None,
    };

    let client = http
        .get_or_build_no_redirects(allow_insecure_tls, None)
        .await
        .map_err(|e| {
            ClassifiedHttpError::transient(
                format!(
                    "Failed building Cross-Seed HTTP client: {}",
                    redact_secrets_in_text(&e.to_string())
                ),
                None,
            )
        })?;

    let mut req = client
        .post(&validated_url)
        .timeout(Duration::from_secs(10))
        .json(body);
    if let Some(key) = header_key {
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
            redact_secrets_in_text(&clean.to_string())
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn cross_seed_blocks_ssrf_invalid_header_and_classifies_statuses() {
        let http = HttpClientFactory::new_default();
        let cancel = CancellationToken::new();
        let body = json!({ "path": "/media/Movies/Dune.mkv" });

        // SSRF blocked -> permanent.
        let err = send_cross_seed_webhook(
            &http,
            "http://169.254.169.254/api/webhook",
            None,
            false,
            &body,
            &cancel,
        )
        .await
        .unwrap_err();
        assert!(err.permanent);

        // Invalid header bytes -> permanent (not retried endlessly).
        let bad_key = SecretString::from("bad\r\nkey".to_string());
        let err = send_cross_seed_webhook(
            &http,
            "http://127.0.0.1:2468/api/webhook",
            Some(&bad_key),
            false,
            &body,
            &cancel,
        )
        .await
        .unwrap_err();
        assert!(err.permanent);

        // Happy path + 3xx permanent + 429 transient with Retry-After + 5xx transient.
        let srv = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/ok"))
            .and(header("X-Api-Key", "cs-secret"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&srv)
            .await;
        Mock::given(method("POST"))
            .and(path("/redir"))
            .respond_with(ResponseTemplate::new(302).insert_header("Location", "https://evil.test"))
            .mount(&srv)
            .await;
        Mock::given(method("POST"))
            .and(path("/rl"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "12"))
            .mount(&srv)
            .await;
        Mock::given(method("POST"))
            .and(path("/err500"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&srv)
            .await;

        let good_key = SecretString::from("cs-secret".to_string());
        assert!(
            send_cross_seed_webhook(
                &http,
                &format!("{}/ok", srv.uri()),
                Some(&good_key),
                false,
                &body,
                &cancel,
            )
            .await
            .is_ok()
        );
        assert!(
            send_cross_seed_webhook(
                &http,
                &format!("{}/redir", srv.uri()),
                Some(&good_key),
                false,
                &body,
                &cancel,
            )
            .await
            .unwrap_err()
            .permanent
        );
        let rl_err = send_cross_seed_webhook(
            &http,
            &format!("{}/rl", srv.uri()),
            Some(&good_key),
            false,
            &body,
            &cancel,
        )
        .await
        .unwrap_err();
        assert!(!rl_err.permanent);
        assert_eq!(rl_err.retry_after, Some(Duration::from_secs(12)));
        assert!(
            !send_cross_seed_webhook(
                &http,
                &format!("{}/err500", srv.uri()),
                Some(&good_key),
                false,
                &body,
                &cancel,
            )
            .await
            .unwrap_err()
            .permanent
        );

        let cancelled = CancellationToken::new();
        cancelled.cancel();
        assert!(
            !send_cross_seed_webhook(
                &http,
                &format!("{}/ok", srv.uri()),
                Some(&good_key),
                false,
                &body,
                &cancelled,
            )
            .await
            .unwrap_err()
            .permanent
        );
    }
}
