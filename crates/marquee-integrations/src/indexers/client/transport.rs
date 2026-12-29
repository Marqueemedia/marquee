//! Resilient HTTP GET transport and secret-redacted error helpers for indexer clients.
//!
//! Owns `send_indexer_get`, `trim_api_key`, `sanitize_url_for_error`, and
//! `sanitize_indexer_error_text`. Does *not* own 3-stage search orchestration (`client::mod`),
//! query building (`client::query`), or XML parsing (`client::xml`).
//! Invariants: isolates circuit breakers per indexer ID (`indexer:{id}`), enforces
//! cloud-metadata + credential + proxy SSRF checks, and scrubs API keys from all error strings.

use std::time::Duration;

use secrecy::ExposeSecret;

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, check_proxy_target_ssrf, is_ssrf_blocked_error,
    read_limited_text, redact_secrets_in_text, redact_url_secrets, reject_cloud_metadata_url,
    reject_url_credentials,
};
use crate::resilience::{GatedRetryError, HttpResilience, is_transient_status, parse_retry_after};

use super::super::{IndexerConfig, IndexerError};

pub(super) const MAX_ERROR_CHARS: usize = 512;

pub(super) fn trim_api_key(config: &IndexerConfig) -> Option<&str> {
    config
        .api_key
        .as_ref()
        .map(|s| s.expose_secret().trim())
        .filter(|s| !s.is_empty())
}

pub(super) fn sanitize_indexer_error_text(raw: &str, config: &IndexerConfig) -> String {
    let mut cleaned: String = raw.chars().filter(|c| !c.is_control()).collect();
    cleaned = redact_secrets_in_text(&cleaned);
    if let Some(key) = trim_api_key(config)
        && key.len() >= 4
    {
        cleaned = cleaned.replace(key, "[REDACTED]");
    }
    if cleaned.chars().count() > MAX_ERROR_CHARS {
        cleaned.chars().take(MAX_ERROR_CHARS).collect()
    } else {
        cleaned
    }
}

pub(super) fn sanitize_url_for_error(url: &str, config: &IndexerConfig) -> String {
    let mut redacted = redact_url_secrets(url);
    if let Some(key) = trim_api_key(config)
        && key.len() >= 4
    {
        redacted = redacted.replace(key, "[REDACTED]");
    }
    redacted
}

pub(super) async fn send_indexer_get(
    http: &HttpClientFactory,
    resilience: &HttpResilience,
    config: &IndexerConfig,
    url: &str,
    query: &[(&str, String)],
    timeout: Duration,
) -> std::result::Result<String, IndexerError> {
    reject_cloud_metadata_url(url).map_err(|e| IndexerError::SsrfBlocked(e.to_string()))?;
    let parsed = url::Url::parse(url.trim())
        .map_err(|_| IndexerError::Other(anyhow::anyhow!("Invalid indexer URL")))?;
    reject_url_credentials(&parsed).map_err(|e| IndexerError::SsrfBlocked(e.to_string()))?;

    let proxy_url = config
        .proxy_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if proxy_url.is_some() {
        check_proxy_target_ssrf(url)
            .await
            .map_err(|e| IndexerError::SsrfBlocked(e.to_string()))?;
    }

    let client = http
        .get_or_build_no_redirects(config.allow_insecure_tls, proxy_url)
        .await
        .map_err(|e| {
            IndexerError::Other(anyhow::anyhow!(
                "{}",
                sanitize_indexer_error_text(&e.to_string(), config)
            ))
        })?;

    // Isolate circuit breakers per indexer ID so one failing tracker behind Prowlarr cannot trip
    // healthy indexers sharing the same Prowlarr origin.
    let provider_label = format!("indexer:{}", config.id);

    let res = resilience
        .send_with_retry_gated(
            &provider_label,
            || async {
                if let Some(rpm) = config.rate_limit_per_min
                    && rpm > 0
                {
                    resilience
                        .check_rate_limit(&config.id, rpm)
                        .await
                        .map_err(|e| IndexerError::LocalRateLimited(e.to_string()))?;
                }
                Ok::<(), IndexerError>(())
            },
            || {
                let mut req = client.get(url).timeout(timeout);
                if !query.is_empty() {
                    req = req.query(query);
                }
                req
            },
        )
        .await
        .map_err(|gated| match gated {
            GatedRetryError::Gate(e) => e,
            GatedRetryError::Http(err) => {
                if err.chain().any(is_ssrf_blocked_error) {
                    return IndexerError::SsrfBlocked(
                        "Blocked indexer URL targeting restricted metadata/link-local address"
                            .to_string(),
                    );
                }
                IndexerError::Other(anyhow::anyhow!(
                    "Indexer request failed ({}): {}",
                    sanitize_url_for_error(url, config),
                    sanitize_indexer_error_text(&err.to_string(), config)
                ))
            }
        })?;

    let status = res.status();
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        let retry_after = parse_retry_after(res.headers()).map(|d| d.as_secs());
        return Err(IndexerError::RateLimited {
            retry_after_secs: retry_after,
        });
    }
    if is_transient_status(status) {
        return Err(IndexerError::TransientHttp(status.as_u16()));
    }
    if !status.is_success() {
        return Err(IndexerError::HttpStatus(status.as_u16()));
    }

    read_limited_text(res, DEFAULT_MAX_RESPONSE_BYTES)
        .await
        .map_err(|e| {
            IndexerError::Other(anyhow::anyhow!(
                "{}",
                sanitize_indexer_error_text(&e.to_string(), config)
            ))
        })
}
