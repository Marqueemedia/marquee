//! Direct Android UnifiedPush HTTP delivery with public-only SSRF enforcement.
//!
//! Owns [`UnifiedPushClient`], [`normalize_allowed_origin`], [`validate_unified_push_endpoint`],
//! and [`validate_unified_push_endpoint_live`]. Does *not* own RFC 8291 encryption
//! (`mobile_push::crypto`) or Metadata Relay forwarding (`mobile_push::relay`).
//! Invariants: non-allowlisted endpoints must use `https://` and resolve strictly to public IPs
//! via `PublicOnlyDnsResolver`; admin-allowlisted LAN/Tailscale origins still reject cloud
//! metadata IPs and URL credentials; resilience keys are isolated per origin (`unified_push:<origin>`).

use reqwest::header::{CONTENT_ENCODING, CONTENT_TYPE};
use url::Url;

use crate::http::{
    HttpClientFactory, is_blocked_metadata_hostname, is_non_public_ip, read_limited_text,
    reject_cloud_metadata_url, reject_url_credentials, same_url_origin,
    validate_public_backchannel_url,
};
use crate::resilience::{ClassifiedHttpError, HttpResilience, parse_retry_after};

use super::{MobilePushError, PushDeliveryOutcome, scrub_push_secrets};

pub const MAX_UNIFIED_PUSH_ENDPOINT_LEN: usize = 1024;
const MAX_ERROR_BODY_BYTES: usize = 16 * 1024;

/// Normalizes an operator-configured UnifiedPush allowlist origin (`http(s)://host[:port]`).
/// Rejects URL credentials, non-empty paths/queries/fragments, and cloud metadata endpoints.
pub fn normalize_allowed_origin(raw: &str) -> Result<String, MobilePushError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 256 || trimmed.chars().any(char::is_control) {
        return Err(MobilePushError::Validation(
            "Invalid UnifiedPush allowed origin".to_string(),
        ));
    }
    let parsed = Url::parse(trimmed).map_err(|_| {
        MobilePushError::Validation(format!("Invalid UnifiedPush allowed origin: '{trimmed}'"))
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(MobilePushError::Validation(
            "UnifiedPush allowed origin must use http:// or https://".to_string(),
        ));
    }
    reject_url_credentials(&parsed).map_err(|e| MobilePushError::Validation(e.to_string()))?;
    if (parsed.path() != "/" && !parsed.path().is_empty())
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(MobilePushError::Validation(
            "UnifiedPush allowed origin must not include a path, query, or fragment".to_string(),
        ));
    }
    reject_cloud_metadata_url(trimmed).map_err(|e| MobilePushError::Ssrf(e.to_string()))?;
    let origin = parsed.origin().ascii_serialization();
    if origin == "null" {
        return Err(MobilePushError::Validation(
            "Opaque origin is not allowed".to_string(),
        ));
    }
    Ok(origin)
}

/// Validates a UnifiedPush endpoint syntactically and against the admin origin allowlist.
/// Returns `(parsed_url, is_admin_allowlisted)`.
pub fn validate_unified_push_endpoint(
    raw_url: &str,
    allowed_origins: &[String],
) -> Result<(Url, bool), MobilePushError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_UNIFIED_PUSH_ENDPOINT_LEN
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(MobilePushError::Validation(
            "UnifiedPush endpoint URL must be 1..=1024 non-whitespace characters".to_string(),
        ));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|_| MobilePushError::Validation("Invalid UnifiedPush endpoint URL".to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(MobilePushError::Validation(
            "UnifiedPush endpoint must use http:// or https://".to_string(),
        ));
    }
    reject_url_credentials(&parsed).map_err(|e| MobilePushError::Validation(e.to_string()))?;
    reject_cloud_metadata_url(trimmed).map_err(|e| MobilePushError::Ssrf(e.to_string()))?;

    let is_allowlisted = allowed_origins
        .iter()
        .any(|origin| same_url_origin(origin, trimmed));

    if !is_allowlisted {
        if parsed.scheme() != "https" {
            return Err(MobilePushError::Ssrf(
                "Non-allowlisted UnifiedPush endpoints must use https://".to_string(),
            ));
        }
        let host = parsed
            .host_str()
            .ok_or_else(|| MobilePushError::Validation("UnifiedPush endpoint missing host".into()))?;
        if is_blocked_metadata_hostname(host) {
            return Err(MobilePushError::Ssrf(
                "UnifiedPush endpoint hostname is blocked".to_string(),
            ));
        }
        let bare = host.trim_start_matches('[').trim_end_matches(']');
        if let Ok(ip) = bare.parse::<std::net::IpAddr>()
            && is_non_public_ip(ip)
        {
            return Err(MobilePushError::Ssrf(
                "Non-allowlisted UnifiedPush endpoints cannot target private or loopback IPs"
                    .to_string(),
            ));
        }
    }

    Ok((parsed, is_allowlisted))
}

/// Async registration-time check that also verifies DNS resolves exclusively to public IPs
/// when the endpoint origin is not explicitly allowlisted by an Admin.
pub async fn validate_unified_push_endpoint_live(
    raw_url: &str,
    allowed_origins: &[String],
) -> Result<(Url, bool), MobilePushError> {
    let (parsed, is_allowlisted) = validate_unified_push_endpoint(raw_url, allowed_origins)?;
    if !is_allowlisted {
        validate_public_backchannel_url(&parsed)
            .await
            .map_err(|e| MobilePushError::Ssrf(e.to_string()))?;
    }
    Ok((parsed, is_allowlisted))
}

/// Direct HTTP client for delivering RFC 8291 ciphertext to Android UnifiedPush distributors.
#[derive(Clone)]
pub struct UnifiedPushClient {
    http: HttpClientFactory,
    resilience: HttpResilience,
}

impl std::fmt::Debug for UnifiedPushClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UnifiedPushClient").finish_non_exhaustive()
    }
}

impl UnifiedPushClient {
    pub fn new(http: HttpClientFactory, resilience: HttpResilience) -> Self {
        Self { http, resilience }
    }

    /// Posts encrypted RFC 8291 `aes128gcm` bytes directly to a user's UnifiedPush distributor.
    pub async fn send_encrypted(
        &self,
        endpoint: &str,
        allowed_origins: &[String],
        ciphertext: &[u8],
        ttl_secs: u32,
        high_priority: bool,
    ) -> Result<PushDeliveryOutcome, MobilePushError> {
        let (parsed, is_allowlisted) = validate_unified_push_endpoint(endpoint, allowed_origins)?;
        let origin = parsed.origin().ascii_serialization();
        let origin_key = format!("unified_push:{origin}");
        self.resilience
            .check_circuit(&origin_key)
            .await
            .map_err(|e| {
                MobilePushError::Http(ClassifiedHttpError::transient(e.to_string(), None))
            })?;

        let client = if is_allowlisted {
            self.http.get_or_build_no_redirects(false, None).await
        } else {
            self.http
                .get_or_build_public_only_no_redirects(false, None)
                .await
        }
        .map_err(|e| {
            let safe = scrub_push_secrets(&e.to_string(), &[endpoint]);
            MobilePushError::Http(ClassifiedHttpError::transient(safe, None))
        })?;

        let ttl = ttl_secs.clamp(60, 604_800).to_string();
        let urgency = if high_priority { "high" } else { "normal" };
        let res = match client
            .post(parsed.as_str())
            .header(CONTENT_TYPE, "application/octet-stream")
            .header(CONTENT_ENCODING, "aes128gcm")
            .header("TTL", ttl)
            .header("Urgency", urgency)
            .body(ciphertext.to_vec())
            .send()
            .await
        {
            Ok(res) => res,
            Err(e) => {
                self.resilience.record_circuit_failure(&origin_key).await;
                let safe = scrub_push_secrets(&e.without_url().to_string(), &[endpoint]);
                return Err(MobilePushError::Http(ClassifiedHttpError::transient(
                    format!("UnifiedPush transport failed: {safe}"),
                    None,
                )));
            }
        };

        let status = res.status();
        if status.is_success() {
            self.resilience.record_circuit_success(&origin_key).await;
            return Ok(PushDeliveryOutcome::Delivered);
        }

        if matches!(status.as_u16(), 404 | 410) {
            self.resilience.record_circuit_success(&origin_key).await;
            return Ok(PushDeliveryOutcome::Unregistered {
                reason: format!("UnifiedPush endpoint returned HTTP {}", status.as_u16()),
            });
        }

        let retry_after = parse_retry_after(res.headers());
        let body = read_limited_text(res, MAX_ERROR_BODY_BYTES)
            .await
            .unwrap_or_default();
        let safe_body = scrub_push_secrets(body.trim(), &[endpoint]);
        let msg = if safe_body.is_empty() {
            format!("UnifiedPush returned HTTP {}", status.as_u16())
        } else {
            let snippet: String = safe_body.chars().take(180).collect();
            format!("UnifiedPush returned HTTP {}: {snippet}", status.as_u16())
        };
        let err = ClassifiedHttpError::from_status_and_retry(status, retry_after, msg);
        if !err.permanent {
            self.resilience.record_circuit_failure(&origin_key).await;
        }
        Err(MobilePushError::Http(err))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn endpoint_validation_blocks_ssrf_and_honors_allowlist() {
        assert!(validate_unified_push_endpoint("http://ntfy.sh/topic", &[]).is_err());
        assert!(validate_unified_push_endpoint("https://127.0.0.1/topic", &[]).is_err());
        assert!(validate_unified_push_endpoint("https://192.168.1.5/topic", &[]).is_err());
        assert!(validate_unified_push_endpoint("https://169.254.169.254/latest", &[]).is_err());
        assert!(validate_unified_push_endpoint("https://user:pass@ntfy.sh/topic", &[]).is_err());

        let (_, allowlisted) =
            validate_unified_push_endpoint("https://ntfy.sh/marquee-abc", &[]).unwrap();
        assert!(!allowlisted);

        let allowed = vec![normalize_allowed_origin("http://192.168.1.50:8080").unwrap()];
        let (_, allowlisted_lan) =
            validate_unified_push_endpoint("http://192.168.1.50:8080/up-token", &allowed).unwrap();
        assert!(allowlisted_lan);
        assert!(
            validate_unified_push_endpoint("http://169.254.169.254/latest", &allowed).is_err()
        );
        assert!(normalize_allowed_origin("http://192.168.1.50:8080/path").is_err());
        assert!(normalize_allowed_origin("http://169.254.169.254").is_err());
    }

    #[tokio::test]
    async fn unified_push_client_handles_delivered_410_and_429() {
        let srv = MockServer::start().await;
        let allowed = vec![normalize_allowed_origin(&srv.uri()).unwrap()];
        let client = UnifiedPushClient::new(HttpClientFactory::new_default(), HttpResilience::new());

        Mock::given(method("POST"))
            .and(path("/ok"))
            .and(header("content-encoding", "aes128gcm"))
            .and(header("content-type", "application/octet-stream"))
            .respond_with(ResponseTemplate::new(201))
            .mount(&srv)
            .await;

        let out = client
            .send_encrypted(
                &format!("{}/ok", srv.uri()),
                &allowed,
                b"ciphertext",
                3600,
                true,
            )
            .await
            .unwrap();
        assert_eq!(out, PushDeliveryOutcome::Delivered);

        Mock::given(method("POST"))
            .and(path("/gone"))
            .respond_with(ResponseTemplate::new(410))
            .mount(&srv)
            .await;
        let gone = client
            .send_encrypted(
                &format!("{}/gone", srv.uri()),
                &allowed,
                b"ciphertext",
                3600,
                false,
            )
            .await
            .unwrap();
        assert!(matches!(gone, PushDeliveryOutcome::Unregistered { .. }));

        Mock::given(method("POST"))
            .and(path("/limited"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "12"))
            .mount(&srv)
            .await;
        let err = client
            .send_encrypted(
                &format!("{}/limited", srv.uri()),
                &allowed,
                b"ciphertext",
                3600,
                false,
            )
            .await
            .unwrap_err();
        assert!(!err.is_permanent());
        if let MobilePushError::Http(http_err) = err {
            assert_eq!(http_err.status, Some(429));
            assert_eq!(
                http_err.retry_after,
                Some(std::time::Duration::from_secs(12))
            );
        } else {
            panic!("expected Http error");
        }
    }
}
