//! Hardened outbound HTTP feed fetcher shared by URL-based import list providers.
//!
//! Owns URL validation, custom auth-header validation, bounded per-hop SSRF-checked redirect
//! handling (stripping secrets on cross-origin redirects), 4 MiB response body caps, and
//! secret scrubbing. Does *not* own XML/JSON payload parsing (`rss_parser/`, `custom_json.rs`).
//! Invariants: uses `get_or_build_no_redirects`, `HttpResilience`, `MetadataSafeDnsResolver`,
//! and per-hop `reject_cloud_metadata_url` (plus `check_proxy_target_ssrf` when proxies are configured).

use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use reqwest::header::{ACCEPT, HeaderName, HeaderValue};
use secrecy::{ExposeSecret, SecretString};
use url::Url;

use crate::http::{
    HttpClientFactory, SsrfBlockedError, check_proxy_target_ssrf, is_ssrf_blocked_error,
    read_limited_bytes, redact_secrets_in_text, redact_url_secrets, reject_cloud_metadata_url,
    same_url_origin,
};
use crate::resilience::{GatedRetryError, HttpResilience};

/// Strict 4 MiB response body ceiling for JSON/RSS import list feeds.
pub const MAX_IMPORT_LIST_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
/// Per-request timeout for external import list feed fetches.
pub const IMPORT_LIST_HTTP_TIMEOUT: Duration = Duration::from_secs(15);
/// Maximum HTTP 3xx redirect hops followed for user-configured feed URLs.
pub const MAX_IMPORT_LIST_REDIRECT_HOPS: usize = 3;
/// Default outbound token-bucket pacing (requests per second) for import list feeds.
pub const IMPORT_LIST_RATE_LIMIT_RPS: u32 = 3;

const FORBIDDEN_AUTH_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "cookie",
    "connection",
    "keep-alive",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "upgrade",
    "origin",
    "referer",
    "forwarded",
    "x-real-ip",
    "accept-encoding",
    "content-type",
    "user-agent",
    "accept",
    "accept-language",
    "if-none-match",
    "if-modified-since",
    "range",
    "expect",
    "metadata-flavor",
    "metadata",
    "x-aws-ec2-metadata-token",
    "x-aws-ec2-metadata-token-ttl-seconds",
];

/// Validates a user-supplied feed URL, enforcing HTTP(S) scheme (or HTTPS-only when
/// `require_https` is true), forbidding embedded userinfo credentials, and blocking cloud metadata.
pub fn validate_feed_url(raw: &str, require_https: bool) -> Result<Url> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("Feed URL is required");
    }
    if trimmed.len() > 2048 || trimmed.chars().any(char::is_control) {
        bail!("Feed URL is invalid or exceeds maximum length");
    }
    let parsed = Url::parse(trimmed).context("Invalid feed URL")?;
    match parsed.scheme() {
        "https" => {}
        "http" if !require_https => {}
        other if require_https => {
            bail!("Feed URL must use https:// (got '{other}')");
        }
        other => {
            bail!("Unsupported URL scheme '{other}'; expected http or https");
        }
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("Feed URL must not contain embedded username or password credentials");
    }
    if parsed.host_str().is_none() {
        bail!("Feed URL is missing a hostname");
    }
    reject_cloud_metadata_url(trimmed)
        .map_err(|e| anyhow::Error::new(SsrfBlockedError(e.to_string())))?;
    Ok(parsed)
}

/// Validates a custom HTTP authentication header name (e.g. `Authorization`, `X-Api-Key`),
/// rejecting CRLF/header-injection characters and transport/security-sensitive headers.
pub fn validate_custom_auth_header_name(raw: &str) -> Result<String> {
    if raw.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
        bail!("Authentication header name contains forbidden control characters");
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("Authentication header name cannot be empty");
    }
    if trimmed.len() > 128 {
        bail!("Authentication header name exceeds 128 characters");
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == ':')
    {
        bail!("Authentication header name contains invalid characters");
    }
    HeaderName::from_bytes(trimmed.as_bytes())
        .map_err(|_| anyhow::anyhow!("Invalid HTTP header name '{trimmed}'"))?;
    let lower = trimmed.to_ascii_lowercase();
    if FORBIDDEN_AUTH_HEADERS.contains(&lower.as_str()) || lower.starts_with("x-forwarded-") {
        bail!("Header '{trimmed}' cannot be used as a custom authentication header");
    }
    Ok(trimmed.to_string())
}

/// Validates a custom HTTP authentication header value against CRLF/control-character injection.
pub fn validate_custom_auth_header_value(raw: &str) -> Result<HeaderValue> {
    if raw.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
        bail!("Authentication header value contains forbidden control characters");
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("Authentication header value cannot be empty");
    }
    if trimmed.len() > 4096 {
        bail!("Authentication header value exceeds 4096 characters");
    }
    let mut hv = HeaderValue::from_str(trimmed)
        .map_err(|_| anyhow::anyhow!("Authentication header value contains invalid HTTP bytes"))?;
    hv.set_sensitive(true);
    Ok(hv)
}

/// Sanitizes an external poster image URL, accepting only strict `https://` URLs with no
/// embedded credentials, no control characters, and non-metadata hosts.
pub fn sanitize_https_poster_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || trimmed.chars().any(char::is_control) {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    if parsed.scheme() != "https" {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    if reject_cloud_metadata_url(trimmed).is_err() {
        return None;
    }
    Some(parsed.to_string())
}

fn percent_encode_unreserved(raw: &str, uppercase_hex: bool) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else if uppercase_hex {
            out.push_str(&format!("%{b:02X}"));
        } else {
            out.push_str(&format!("%{b:02x}"));
        }
    }
    out
}

fn scrub_needle_variants(scrubbed: &mut String, needle: &str) {
    let clean = needle.trim();
    if clean.len() < 4 {
        return;
    }
    if scrubbed.contains(clean) {
        *scrubbed = scrubbed.replace(clean, "REDACTED");
    }
    let encoded_upper = percent_encode_unreserved(clean, true);
    if encoded_upper != clean {
        if scrubbed.contains(&encoded_upper) {
            *scrubbed = scrubbed.replace(&encoded_upper, "REDACTED");
        }
        let encoded_lower = percent_encode_unreserved(clean, false);
        if encoded_lower != encoded_upper && scrubbed.contains(&encoded_lower) {
            *scrubbed = scrubbed.replace(&encoded_lower, "REDACTED");
        }
    }
}

/// Scrubs URL secrets, standard auth tokens, and literal/scheme-stripped/percent-encoded
/// occurrences of `secret` from text.
pub fn scrub_secret_text(raw: &str, secret: Option<&SecretString>) -> String {
    let mut scrubbed = redact_secrets_in_text(raw);
    if let Some(sec) = secret {
        let val = sec.expose_secret().trim();
        scrub_needle_variants(&mut scrubbed, val);
        if let Some((_, rest)) = val.split_once(char::is_whitespace) {
            scrub_needle_variants(&mut scrubbed, rest.trim());
        }
    }
    scrubbed
}

/// Configuration for [`fetch_feed_bytes`].
pub struct FeedFetchOptions<'a> {
    pub provider_label: &'a str,
    pub rate_limit_rps: u32,
    pub accept: &'a str,
    pub require_https: bool,
    /// Optional exact-host allowlist (checked case-insensitively on initial URL and every redirect).
    pub allowed_hosts: &'a [&'a str],
    /// Optional custom auth header `(header_name, secret_value)` sent only to the initial origin.
    pub auth_header: Option<(&'a str, &'a SecretString)>,
    pub max_bytes: usize,
}

fn check_allowed_hosts(
    url: &Url,
    allowed_hosts: &[&str],
    require_https: bool,
    provider_label: &str,
) -> Result<()> {
    if allowed_hosts.is_empty() {
        return Ok(());
    }
    let host = url
        .host_str()
        .context("Feed URL is missing a hostname")?
        .trim_end_matches('.');
    if !allowed_hosts
        .iter()
        .any(|allowed| host.eq_ignore_ascii_case(allowed))
    {
        bail!(
            "{provider_label} feed host is not in the allowed host list (expected {})",
            allowed_hosts.join(" or ")
        );
    }
    if require_https && url.port().is_some_and(|p| p != 443) {
        bail!("{provider_label} feed URL must use the default HTTPS port (443)");
    }
    Ok(())
}

fn has_env_outbound_proxy() -> bool {
    ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]
        .iter()
        .any(|k| std::env::var(k).is_ok_and(|v| !v.trim().is_empty()))
}

fn resolve_redirect_target(
    initial_url: &Url,
    current_url: &Url,
    location: &str,
    require_https: &mut bool,
    auth_allowed: &mut bool,
    secret_ref: Option<&SecretString>,
) -> Result<Url> {
    let next_url = current_url
        .join(location)
        .map_err(|_| anyhow::anyhow!("Invalid redirect Location URL"))?;
    let validated_next = validate_feed_url(next_url.as_str(), *require_https)
        .map_err(|e| preserve_ssrf_or_scrub(e, secret_ref))?;
    *require_https |= validated_next.scheme() == "https";
    if !same_url_origin(initial_url.as_str(), validated_next.as_str()) {
        *auth_allowed = false;
    }
    Ok(validated_next)
}

fn preserve_ssrf_or_scrub(err: anyhow::Error, secret_ref: Option<&SecretString>) -> anyhow::Error {
    if is_ssrf_blocked_error(err.as_ref()) {
        err
    } else {
        anyhow::anyhow!("{}", scrub_secret_text(&err.to_string(), secret_ref))
    }
}

/// Fetches a bounded import list feed with per-hop SSRF validation, no automatic redirects,
/// monotonic HTTPS & cross-origin auth-header latching, `HttpResilience` rate limiting/retries,
/// and secret redaction.
pub async fn fetch_feed_bytes(
    http: &HttpClientFactory,
    resilience: &HttpResilience,
    raw_url: &str,
    opts: FeedFetchOptions<'_>,
) -> Result<Vec<u8>> {
    let secret_ref = opts.auth_header.map(|(_, s)| s);
    let validated_auth: Option<(HeaderName, HeaderValue)> = match opts.auth_header {
        Some((name, secret)) => {
            let clean_name = validate_custom_auth_header_name(name)?;
            let header_name = HeaderName::from_bytes(clean_name.as_bytes())
                .map_err(|_| anyhow::anyhow!("Invalid HTTP header name"))?;
            let header_val = validate_custom_auth_header_value(secret.expose_secret())?;
            Some((header_name, header_val))
        }
        None => None,
    };

    let mut current_url = validate_feed_url(raw_url, opts.require_https)
        .map_err(|e| preserve_ssrf_or_scrub(e, secret_ref))?;
    let initial_url = current_url.clone();
    // Latch HTTPS monotonically: allow http->https upgrades, block https->http downgrades.
    let mut require_https = opts.require_https || current_url.scheme() == "https";
    // Latch auth monotonically: once a redirect leaves initial_url's origin, never re-attach
    // credentials even if a later hop redirects back (blocks A -> B -> A replay).
    let mut auth_allowed = validated_auth.is_some();

    let client = http
        .get_or_build_no_redirects(false, None)
        .await
        .map_err(|e| preserve_ssrf_or_scrub(e, secret_ref))?;

    let rate_key = format!("import_list:{}", opts.provider_label);
    let rps = opts.rate_limit_rps.max(1);
    let env_proxy_active = has_env_outbound_proxy();

    for hop in 0..=MAX_IMPORT_LIST_REDIRECT_HOPS {
        check_allowed_hosts(
            &current_url,
            opts.allowed_hosts,
            require_https,
            opts.provider_label,
        )?;
        reject_cloud_metadata_url(current_url.as_str())
            .map_err(|e| anyhow::Error::new(SsrfBlockedError(e.to_string())))?;
        if env_proxy_active {
            check_proxy_target_ssrf(current_url.as_str())
                .await
                .map_err(|e| preserve_ssrf_or_scrub(e, secret_ref))?;
        }

        let send_auth = auth_allowed;
        let target_url = current_url.as_str().to_string();
        let accept = opts.accept;

        let res = match resilience
            .send_with_retry_gated(
                opts.provider_label,
                || async {
                    resilience.acquire_rate_limit(&rate_key, rps).await;
                    Ok::<(), std::convert::Infallible>(())
                },
                || {
                    let mut req = client
                        .get(&target_url)
                        .timeout(IMPORT_LIST_HTTP_TIMEOUT)
                        .header(ACCEPT, accept);
                    if send_auth
                        && let Some((ref name, ref val)) = validated_auth
                    {
                        req = req.header(name, val);
                    }
                    req
                },
            )
            .await
        {
            Ok(res) => res,
            Err(GatedRetryError::Http(err)) => {
                if is_ssrf_blocked_error(err.as_ref()) {
                    return Err(err);
                }
                bail!(
                    "{} feed request failed: {}",
                    opts.provider_label,
                    scrub_secret_text(&err.to_string(), secret_ref)
                );
            }
            Err(GatedRetryError::Gate(infallible)) => match infallible {},
        };

        let status = res.status();
        if matches!(
            status,
            StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT
        ) {
            if hop >= MAX_IMPORT_LIST_REDIRECT_HOPS {
                bail!(
                    "{} feed exceeded maximum redirect limit ({MAX_IMPORT_LIST_REDIRECT_HOPS})",
                    opts.provider_label
                );
            }
            let loc = res
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .context("Redirect response missing Location header")?;
            let validated_next = resolve_redirect_target(
                &initial_url,
                &current_url,
                loc,
                &mut require_https,
                &mut auth_allowed,
                secret_ref,
            )?;
            drop(res);
            current_url = validated_next;
            continue;
        }

        if !status.is_success() {
            let safe_url =
                scrub_secret_text(&redact_url_secrets(current_url.as_str()), secret_ref);
            bail!(
                "{} feed returned HTTP {status} ({safe_url})",
                opts.provider_label
            );
        }

        let bytes = read_limited_bytes(res, opts.max_bytes)
            .await
            .map_err(|e| anyhow::anyhow!("{}", scrub_secret_text(&e.to_string(), secret_ref)))?;
        return Ok(bytes);
    }

    bail!(
        "{} feed redirect loop terminated unexpectedly",
        opts.provider_label
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_custom_auth_headers_and_rejects_injection_or_forbidden_names() {
        assert_eq!(
            validate_custom_auth_header_name("Authorization").unwrap(),
            "Authorization"
        );
        assert_eq!(
            validate_custom_auth_header_name("X-Api-Key").unwrap(),
            "X-Api-Key"
        );
        for bad in [
            "",
            "Host",
            "cookie",
            "Content-Length",
            "Transfer-Encoding",
            "X-Forwarded-For",
            "X-Forwarded-Custom",
            "User-Agent",
            "Accept",
            "Accept-Language",
            "Metadata-Flavor",
            "X-Aws-Ec2-Metadata-Token",
            "Bad\r\nHeader",
            "Authorization\r\n",
            "Has Space",
            "Colon:Name",
        ] {
            assert!(
                validate_custom_auth_header_name(bad).is_err(),
                "expected rejection for header name {bad:?}"
            );
        }
        assert!(validate_custom_auth_header_value("Bearer tok_123").is_ok());
        assert!(validate_custom_auth_header_value("bad\r\ninjected").is_err());
        assert!(validate_custom_auth_header_value("  tok\n").is_err());
        assert!(validate_custom_auth_header_value("   ").is_err());

        // Scheme-stripped and mixed-case upper/lowercase percent-encoded secret scrubbing
        let bearer = SecretString::from("Bearer My/Secret+Tok".to_string());
        let scrubbed = scrub_secret_text(
            "failed with My/Secret+Tok, My%2FSecret%2BTok, and My%2fSecret%2bTok in logs",
            Some(&bearer),
        );
        assert!(!scrubbed.contains("My/Secret+Tok"));
        assert!(!scrubbed.contains("My%2FSecret%2BTok"));
        assert!(!scrubbed.contains("My%2fSecret%2bTok"));
    }

    #[test]
    fn sanitize_https_poster_url_enforces_https_and_rejects_metadata() {
        assert_eq!(
            sanitize_https_poster_url("https://a.ltrbxd.com/resized/film-poster/1.jpg").as_deref(),
            Some("https://a.ltrbxd.com/resized/film-poster/1.jpg")
        );
        assert!(sanitize_https_poster_url("http://insecure.example/a.jpg").is_none());
        assert!(sanitize_https_poster_url("javascript:alert(1)").is_none());
        assert!(sanitize_https_poster_url("https://169.254.169.254/latest").is_none());
        assert!(sanitize_https_poster_url("https://user:pass@cdn.example/a.jpg").is_none());
    }

    #[tokio::test]
    async fn fetch_feed_bytes_hardens_redirects_ssrf_and_allowed_hosts() {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let srv_a = MockServer::start().await;
        let srv_b = MockServer::start().await;
        let http = HttpClientFactory::new_default();
        let res = HttpResilience::new();

        // 1. Direct cloud metadata IPs (AWS EKS fd00:ec2::23 & Oracle 192.0.0.192) preserve SsrfBlockedError
        for url in [
            "http://[fd00:ec2::23]/creds",
            "http://192.0.0.192/opc/v2/instance/",
            "http://metadata.azure.internal/metadata/instance",
        ] {
            let err = fetch_feed_bytes(
                &http,
                &res,
                url,
                FeedFetchOptions {
                    provider_label: "test",
                    rate_limit_rps: 10,
                    accept: "*/*",
                    require_https: false,
                    allowed_hosts: &[],
                    auth_header: None,
                    max_bytes: 1024,
                },
            )
            .await
            .unwrap_err();
            assert!(
                is_ssrf_blocked_error(err.as_ref()),
                "expected SsrfBlockedError for {url}, got: {err}"
            );
        }

        // 2. A -> B -> A redirect MUST NOT re-attach auth header on hop 3
        let secret = SecretString::from("Bearer aba-secret-999".to_string());
        Mock::given(method("GET"))
            .and(path("/aba-start"))
            .and(header("Authorization", "Bearer aba-secret-999"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("Location", format!("{}/aba-bounce", srv_b.uri())),
            )
            .mount(&srv_a)
            .await;
        Mock::given(method("GET"))
            .and(path("/aba-bounce"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("Location", format!("{}/aba-final", srv_a.uri())),
            )
            .mount(&srv_b)
            .await;
        Mock::given(method("GET"))
            .and(path("/aba-final"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .mount(&srv_a)
            .await;

        let body = fetch_feed_bytes(
            &http,
            &res,
            &format!("{}/aba-start", srv_a.uri()),
            FeedFetchOptions {
                provider_label: "test",
                rate_limit_rps: 20,
                accept: "*/*",
                require_https: false,
                allowed_hosts: &[],
                auth_header: Some(("Authorization", &secret)),
                max_bytes: 1024,
            },
        )
        .await
        .unwrap();
        assert_eq!(body, b"ok");
        let a_reqs = srv_a.received_requests().await.unwrap();
        let final_req = a_reqs.iter().find(|r| r.url.path() == "/aba-final").unwrap();
        assert!(
            !final_req.headers.contains_key("authorization"),
            "A -> B -> A redirect must not re-attach auth header"
        );

        // 3. >3 redirect hops rejected
        for i in 0..=3 {
            Mock::given(method("GET"))
                .and(path(format!("/hop-{i}")))
                .respond_with(
                    ResponseTemplate::new(302).insert_header("Location", format!("/hop-{}", i + 1)),
                )
                .mount(&srv_a)
                .await;
        }
        let hop_err = fetch_feed_bytes(
            &http,
            &res,
            &format!("{}/hop-0", srv_a.uri()),
            FeedFetchOptions {
                provider_label: "test",
                rate_limit_rps: 20,
                accept: "*/*",
                require_https: false,
                allowed_hosts: &[],
                auth_header: None,
                max_bytes: 1024,
            },
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(hop_err.contains("maximum redirect limit"), "got: {hop_err}");

        // 4. 305 Use Proxy must NOT be followed
        Mock::given(method("GET"))
            .and(path("/use-proxy"))
            .respond_with(
                ResponseTemplate::new(305).insert_header("Location", format!("{}/aba-final", srv_a.uri())),
            )
            .mount(&srv_a)
            .await;
        let err_305 = fetch_feed_bytes(
            &http,
            &res,
            &format!("{}/use-proxy", srv_a.uri()),
            FeedFetchOptions {
                provider_label: "test",
                rate_limit_rps: 20,
                accept: "*/*",
                require_https: false,
                allowed_hosts: &[],
                auth_header: None,
                max_bytes: 1024,
            },
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err_305.contains("305"), "305 must fail instead of redirecting: {err_305}");

        // 5. allowed_hosts enforced on redirect target & HTTPS->HTTP downgrade blocked
        Mock::given(method("GET"))
            .and(path("/to-evil"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("Location", "http://evil.example/payload"),
            )
            .mount(&srv_a)
            .await;
        let host_err = fetch_feed_bytes(
            &http,
            &res,
            &format!("{}/to-evil", srv_a.uri()),
            FeedFetchOptions {
                provider_label: "test",
                rate_limit_rps: 20,
                accept: "*/*",
                require_https: false,
                allowed_hosts: &["127.0.0.1"],
                auth_header: None,
                max_bytes: 1024,
            },
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(host_err.contains("allowed host list"), "got: {host_err}");

        // 6. Redirect to metadata preserves SsrfBlockedError
        Mock::given(method("GET"))
            .and(path("/to-meta"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("Location", "http://192.0.0.192/opc/v2/instance/"),
            )
            .mount(&srv_a)
            .await;
        let redir_meta_err = fetch_feed_bytes(
            &http,
            &res,
            &format!("{}/to-meta", srv_a.uri()),
            FeedFetchOptions {
                provider_label: "test",
                rate_limit_rps: 20,
                accept: "*/*",
                require_https: false,
                allowed_hosts: &[],
                auth_header: None,
                max_bytes: 1024,
            },
        )
        .await
        .unwrap_err();
        assert!(
            is_ssrf_blocked_error(redir_meta_err.as_ref()),
            "redirect to metadata must preserve SsrfBlockedError, got: {redir_meta_err}"
        );

        // 7. Monotonic HTTPS latching blocks https->http AND http->https->http downgrades
        let init_https = Url::parse("https://feeds.example/start").unwrap();
        let mut req_https = true;
        let mut auth_ok = true;
        assert!(
            resolve_redirect_target(
                &init_https,
                &init_https,
                "http://feeds.example/downgrade",
                &mut req_https,
                &mut auth_ok,
                None,
            )
            .is_err()
        );
        let init_http = Url::parse("http://feeds.example/start").unwrap();
        let mut upgraded_https = false;
        let mut auth_up = true;
        let hop1 = resolve_redirect_target(
            &init_http,
            &init_http,
            "https://feeds.example/secure",
            &mut upgraded_https,
            &mut auth_up,
            None,
        )
        .unwrap();
        assert!(upgraded_https, "http->https upgrade must latch require_https");
        assert!(!auth_up, "scheme change must strip auth");
        assert!(
            resolve_redirect_target(
                &init_http,
                &hop1,
                "http://feeds.example/downgrade",
                &mut upgraded_https,
                &mut auth_up,
                None,
            )
            .is_err(),
            "downgrade after http->https upgrade must be blocked"
        );
    }
}
