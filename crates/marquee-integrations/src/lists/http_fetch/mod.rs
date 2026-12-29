//! Hardened outbound HTTP feed fetcher shared by URL-based import list providers.
//!
//! Owns URL validation, custom auth-header validation, per-hop SSRF-checked redirects,
//! 4 MiB body caps, and secret scrubbing. Does *not* parse XML/JSON (`rss_parser/`, `custom_json.rs`).
//! Invariants: no automatic redirects, monotonic HTTPS & cross-origin auth latching, and
//! `PublicOnlyDnsResolver` + `validate_redirect_target` blocking public-to-private pivots.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use reqwest::header::{ACCEPT, HeaderName, HeaderValue};
use secrecy::{ExposeSecret, SecretString};
use url::Url;

use crate::http::{
    HttpClientFactory, SsrfBlockedError, is_public_origin_url, is_ssrf_blocked_error,
    read_limited_bytes, redact_secrets_in_text, redact_url_secrets, reject_cloud_metadata_url,
    same_url_origin, validate_redirect_target,
};
use crate::resilience::{
    CircuitBreakerOpenError, ClassifiedHttpError, GatedRetryError, HttpResilience,
};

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
    if reject_cloud_metadata_url(trimmed).is_err() || !is_public_origin_url(&parsed) {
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

#[allow(clippy::too_many_arguments)]
async fn resolve_redirect_target(
    initial_url: &Url,
    current_url: &Url,
    raw_location: &str,
    started_public: bool,
    allowed_hosts: &[&str],
    provider_label: &str,
    require_https: &mut bool,
    auth_allowed: &mut bool,
    secret_ref: Option<&SecretString>,
) -> Result<Url> {
    if raw_location.chars().any(char::is_control) {
        return Err(anyhow::Error::new(SsrfBlockedError(
            "Redirect Location header contains control characters".to_string(),
        )));
    }
    let trimmed = raw_location.trim();
    if trimmed.is_empty() {
        bail!("Redirect response missing Location header");
    }
    let preliminary = current_url
        .join(trimmed)
        .map_err(|_| anyhow::anyhow!("Invalid redirect Location URL"))?;
    let preliminary = validate_feed_url(preliminary.as_str(), *require_https)
        .map_err(|e| preserve_ssrf_or_scrub(e, secret_ref))?;
    // Enforce exact-host allowlist before issuing any DNS lookup on the redirect target.
    check_allowed_hosts(&preliminary, allowed_hosts, *require_https, provider_label)?;
    let validated_next = validate_redirect_target(current_url, trimmed, started_public)
        .await
        .map_err(|e| preserve_ssrf_or_scrub(e, secret_ref))?;
    let validated_next = validate_feed_url(validated_next.as_str(), *require_https)
        .map_err(|e| preserve_ssrf_or_scrub(e, secret_ref))?;
    *require_https |= validated_next.scheme() == "https";
    if !same_url_origin(initial_url.as_str(), validated_next.as_str()) {
        *auth_allowed = false;
    }
    Ok(validated_next)
}

fn preserve_typed_or_scrub(err: anyhow::Error, secret_ref: Option<&SecretString>) -> anyhow::Error {
    if is_ssrf_blocked_error(err.as_ref()) {
        return err;
    }
    if let Some(classified) = err.downcast_ref::<ClassifiedHttpError>() {
        let mut scrubbed = classified.clone();
        scrubbed.message = scrub_secret_text(&classified.message, secret_ref);
        return anyhow::Error::new(scrubbed);
    }
    if err.downcast_ref::<CircuitBreakerOpenError>().is_some() {
        return err;
    }
    anyhow::anyhow!("{}", scrub_secret_text(&err.to_string(), secret_ref))
}

fn preserve_ssrf_or_scrub(err: anyhow::Error, secret_ref: Option<&SecretString>) -> anyhow::Error {
    preserve_typed_or_scrub(err, secret_ref)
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
    let mut entered_public = is_public_origin_url(&initial_url);
    // Latch HTTPS monotonically: allow http->https upgrades, block https->http downgrades.
    let mut require_https = opts.require_https || current_url.scheme() == "https";
    // Latch auth monotonically: once a redirect leaves initial_url's origin, never re-attach
    // credentials even if a later hop redirects back (blocks A -> B -> A replay).
    let mut auth_allowed = validated_auth.is_some();

    let rate_key = format!("import_list:{}", opts.provider_label);
    let rps = opts.rate_limit_rps.max(1);

    for hop in 0..=MAX_IMPORT_LIST_REDIRECT_HOPS {
        check_allowed_hosts(
            &current_url,
            opts.allowed_hosts,
            require_https,
            opts.provider_label,
        )?;
        reject_cloud_metadata_url(current_url.as_str())
            .map_err(|e| anyhow::Error::new(SsrfBlockedError(e.to_string())))?;

        let client = if entered_public {
            http.build_public_only_no_redirects()
                .map_err(|e| preserve_ssrf_or_scrub(e, secret_ref))?
        } else {
            http.get_or_build_no_redirects(false, None)
                .await
                .map_err(|e| preserve_ssrf_or_scrub(e, secret_ref))?
        };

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
                if is_ssrf_blocked_error(err.as_ref())
                    || err.downcast_ref::<CircuitBreakerOpenError>().is_some()
                    || err.downcast_ref::<ClassifiedHttpError>().is_some()
                {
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
                .context("Redirect response missing Location header")?;
            let validated_next = resolve_redirect_target(
                &initial_url,
                &current_url,
                loc,
                entered_public,
                opts.allowed_hosts,
                opts.provider_label,
                &mut require_https,
                &mut auth_allowed,
                secret_ref,
            )
            .await?;
            entered_public |= is_public_origin_url(&validated_next);
            drop(res);
            current_url = validated_next;
            continue;
        }

        if !status.is_success() {
            let safe_url =
                scrub_secret_text(&redact_url_secrets(current_url.as_str()), secret_ref);
            let classified = ClassifiedHttpError::from_status_and_headers(
                status,
                res.headers(),
                format!("{} feed returned HTTP {status} ({safe_url})", opts.provider_label),
            );
            return Err(anyhow::Error::new(classified));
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
mod tests;
