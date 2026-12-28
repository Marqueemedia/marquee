//! HTTP/SSRF URL, API-path, query-parameter, and redacted display-URL validators for acquisition.
//!
//! Owns `validate_indexer_url`, `validate_api_path`, `validate_additional_params`,
//! `validate_http_url_no_creds`, and `redact_display_url`. Does *not* own filesystem path checks
//! (`validation::paths`) or entity-to-view mapping (`validation::views`).
//! Invariants: caps plaintext `TorrentRss` URLs at 2048 chars, rejects `enc:` prefix spoofing in
//! `additional_params`, and rejects whitespace or protocol-relative `//` in `api_path`.

use marquee_domain::IndexerProtocol;
use marquee_integrations::http::{
    redact_url_secrets, reject_cloud_metadata_url, validate_base_url,
};

use crate::error::CoreError;

const MAX_TORRENT_RSS_URL_CHARS: usize = 2048;

pub(crate) fn validate_indexer_url(
    protocol: IndexerProtocol,
    raw: &str,
) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "base_url must not contain control characters",
            Some("base_url"),
        ));
    }
    if protocol == IndexerProtocol::TorrentRss {
        if trimmed.chars().count() > MAX_TORRENT_RSS_URL_CHARS {
            return Err(CoreError::validation(
                format!("RSS base_url must not exceed {MAX_TORRENT_RSS_URL_CHARS} characters"),
                Some("base_url"),
            ));
        }
        reject_cloud_metadata_url(trimmed).map_err(|e| {
            CoreError::validation(format!("Invalid base_url: {e}"), Some("base_url"))
        })?;
        let parsed = url::Url::parse(trimmed)
            .map_err(|_| CoreError::validation("Invalid RSS base_url", Some("base_url")))?;
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(CoreError::validation(
                "base_url must not contain embedded username or password credentials",
                Some("base_url"),
            ));
        }
        if parsed.fragment().is_some() {
            return Err(CoreError::validation(
                "base_url must not contain a URL fragment",
                Some("base_url"),
            ));
        }
        return Ok(trimmed.to_string());
    }
    validate_http_url_no_creds(trimmed, "base_url")
}

pub(crate) fn validate_api_path(raw: Option<&str>) -> Result<String, CoreError> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok("/api".to_string());
    };
    if trimmed.chars().count() > 128
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(CoreError::validation(
            "api_path must be 1..128 non-control, non-whitespace characters",
            Some("api_path"),
        ));
    }
    if !trimmed.starts_with('/')
        || trimmed.starts_with("//")
        || trimmed.contains("..")
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains('\\')
    {
        return Err(CoreError::validation(
            "api_path must start with single '/' and cannot contain '..', '?', '#', or '\\'",
            Some("api_path"),
        ));
    }
    Ok(trimmed.to_string())
}

pub(crate) fn validate_additional_params(raw: Option<&str>) -> Result<Option<String>, CoreError> {
    let Some(trimmed) = raw
        .map(|s| s.trim().trim_start_matches(['?', '&']).trim())
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    if trimmed.starts_with("enc:") {
        return Err(CoreError::validation(
            "additional_params must not start with reserved prefix 'enc:'",
            Some("additional_params"),
        ));
    }
    if trimmed.chars().count() > 512 || trimmed.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "additional_params must not exceed 512 characters or contain control bytes",
            Some("additional_params"),
        ));
    }
    Ok(Some(trimmed.to_string()))
}

pub(crate) fn validate_http_url_no_creds(raw: &str, field: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.chars().any(char::is_control) {
        return Err(CoreError::validation(
            format!("{field} must not contain control characters"),
            Some(field),
        ));
    }
    let clean = validate_base_url(trimmed, trimmed)
        .map_err(|e| CoreError::validation(format!("Invalid {field}: {e}"), Some(field)))?;
    if clean.chars().count() > 512 {
        return Err(CoreError::validation(
            format!("{field} must not exceed 512 characters"),
            Some(field),
        ));
    }
    let parsed = url::Url::parse(&clean)
        .map_err(|_| CoreError::validation(format!("Invalid {field}"), Some(field)))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(CoreError::validation(
            format!("{field} must not contain embedded username or password credentials"),
            Some(field),
        ));
    }
    Ok(clean)
}

pub(crate) fn redact_display_url(raw: &str) -> String {
    let redacted = redact_url_secrets(raw);
    if !raw.trim().ends_with('/') && !redacted.contains('?') && !redacted.contains('#') {
        redacted.trim_end_matches('/').to_string()
    } else {
        redacted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_api_path_and_additional_params_guards() {
        assert!(validate_api_path(Some("//evil.host/api")).is_err());
        assert!(validate_api_path(Some("/api v1")).is_err());
        assert!(validate_api_path(Some("/torznab/api")).is_ok());

        assert!(validate_additional_params(Some("enc:v3:spoof")).is_err());
        assert_eq!(
            validate_additional_params(Some("?passkey=abc&freeleech=1")).unwrap(),
            Some("passkey=abc&freeleech=1".to_string())
        );
        assert_eq!(validate_additional_params(Some("???&")).unwrap(), None);
        assert!(validate_additional_params(Some("freeleech=1")).is_ok());

        let long_rss = format!("https://tracker.example/rss?passkey={}", "a".repeat(2050));
        assert!(validate_indexer_url(IndexerProtocol::TorrentRss, &long_rss).is_err());
        let ok_rss = format!("https://tracker.example/rss?passkey={}", "a".repeat(450));
        assert!(validate_indexer_url(IndexerProtocol::TorrentRss, &ok_rss).is_ok());
    }
}
