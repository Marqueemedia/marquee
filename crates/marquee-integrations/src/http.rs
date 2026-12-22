//! Hardened `rustls` HTTP client factory, SSRF/DNS guardrails, bounded readers, and URL redaction.
//!
//! Owns `HttpClientFactory`, cloud-metadata IP/DNS blocking (`is_blocked_metadata_ip`,
//! `SsrfBlockedError`), base-URL validation, `DEFAULT_MAX_RESPONSE_BYTES` caps, and secret
//! redaction in URLs/logs. Does *not* own retry/rate-limit/circuit-breaker state (`resilience.rs`).
//! Invariants: instance-owned Moka client cache (no globals) and strict `rustls` TLS only.

use std::future::ready;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use moka::future::Cache;
use moka::ops::compute::{CompResult, Op};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{Certificate, Client, Proxy};
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use url::Url;

pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
pub const SMALL_MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

const SENSITIVE_QUERY_KEYS: &[&str] = &[
    "apikey",
    "api_key",
    "api_token",
    "x-plex-token",
    "x-emby-token",
    "x-api-key",
    "passkey",
    "torrent_pass",
    "authkey",
    "rsskey",
    "rss_key",
    "dlkey",
    "download_key",
    "signature",
    "hmac",
    "pid",
    "token",
    "access_token",
    "client_secret",
    "sig",
    "key",
    "secret",
    "password",
    "pwd",
    "auth",
];

fn is_blocked_metadata_v4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    (o[0] == 169 && o[1] == 254) // link-local / AWS/GCP/Azure metadata
        || o == [100, 100, 100, 200] // Alibaba metadata
        || o[0] == 0 // "this network" / unspecified (0.0.0.0/8)
        || v4.is_multicast()
        || v4.is_broadcast()
}

/// Returns true if an IP address belongs to cloud instance metadata, link-local,
/// unspecified, multicast, broadcast, or NAT64/SIIT ranges embedding those IPv4s.
pub fn is_blocked_metadata_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => is_blocked_metadata_v4(v4),
        IpAddr::V6(v6) => {
            if v6 == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254)
                || (v6.segments()[0] & 0xffc0) == 0xfe80
                || v6.is_unspecified()
                || v6.is_multicast()
            {
                return true;
            }
            let seg = v6.segments();
            // NAT64 well-known prefix 64:ff9b::/96, local-use NAT64 64:ff9b:1::/48,
            // SIIT ::ffff:0:0/96, or deprecated IPv4-compatible ::/96 (excluding :: and ::1).
            let is_nat64 = seg[0] == 0x0064
                && seg[1] == 0xff9b
                && seg[2] == 0
                && seg[3] == 0
                && seg[4] == 0
                && seg[5] == 0;
            let is_local_nat64 = seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2] == 0x0001;
            let is_siit = seg[0] == 0
                && seg[1] == 0
                && seg[2] == 0
                && seg[3] == 0
                && seg[4] == 0xffff
                && seg[5] == 0;
            let is_ipv4_compat = seg[0] == 0
                && seg[1] == 0
                && seg[2] == 0
                && seg[3] == 0
                && seg[4] == 0
                && seg[5] == 0
                && !v6.is_loopback()
                && !v6.is_unspecified();
            if is_nat64 || is_local_nat64 || is_siit || is_ipv4_compat {
                let embedded = Ipv4Addr::new(
                    (seg[6] >> 8) as u8,
                    (seg[6] & 0xff) as u8,
                    (seg[7] >> 8) as u8,
                    (seg[7] & 0xff) as u8,
                );
                return is_blocked_metadata_v4(embedded);
            }
            // 6to4 prefix 2002::/16 embeds IPv4 in segments 1..=2.
            if seg[0] == 0x2002 {
                let embedded = Ipv4Addr::new(
                    (seg[1] >> 8) as u8,
                    (seg[1] & 0xff) as u8,
                    (seg[2] >> 8) as u8,
                    (seg[2] & 0xff) as u8,
                );
                return is_blocked_metadata_v4(embedded);
            }
            // Teredo prefix 2001:0000::/32 embeds bitwise-inverted IPv4 in segments 6..=7.
            if seg[0] == 0x2001 && seg[1] == 0x0000 {
                let embedded = Ipv4Addr::new(
                    !((seg[6] >> 8) as u8),
                    !((seg[6] & 0xff) as u8),
                    !((seg[7] >> 8) as u8),
                    !((seg[7] & 0xff) as u8),
                );
                return is_blocked_metadata_v4(embedded);
            }
            false
        }
    }
}

/// Custom error returned by `MetadataSafeDnsResolver` so callers (such as `resolve_torrent_payload`)
/// can distinguish SSRF policy blocks from ordinary network errors and never fall back.
#[derive(Debug)]
pub struct SsrfBlockedError(pub String);

impl std::fmt::Display for SsrfBlockedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SsrfBlockedError {}

/// Checks whether an error chain contains a DNS SSRF block (`SsrfBlockedError` or `PermissionDenied`).
pub fn is_ssrf_blocked_error(err: &(dyn std::error::Error + 'static)) -> bool {
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(err);
    while let Some(e) = cur {
        if e.is::<SsrfBlockedError>() {
            return true;
        }
        if let Some(io_err) = e.downcast_ref::<std::io::Error>()
            && io_err.kind() == std::io::ErrorKind::PermissionDenied
        {
            return true;
        }
        cur = e.source();
    }
    false
}

/// Rejects any resolved socket address in a blocked cloud metadata / link-local range.
pub fn reject_blocked_metadata_addrs(addrs: &[SocketAddr]) -> Result<()> {
    for addr in addrs {
        if is_blocked_metadata_ip(addr.ip()) {
            return Err(anyhow::Error::new(SsrfBlockedError(
                "Resolved address is in a blocked cloud metadata / link-local range".to_string(),
            )));
        }
    }
    Ok(())
}

/// Pre-flight DNS SSRF check for requests routed through an outbound HTTP/SOCKS proxy.
///
/// When a request uses a proxy, `reqwest` sends the target hostname to the proxy instead of
/// invoking `MetadataSafeDnsResolver` on the target host. This helper checks literal metadata
/// hosts/IPs and resolves domain names locally via `tokio::net::lookup_host`, failing closed
/// with `SsrfBlockedError` if any resolved A/AAAA record is a blocked cloud metadata / link-local IP.
pub async fn check_proxy_target_ssrf(raw_url: &str) -> Result<()> {
    reject_cloud_metadata_url(raw_url).map_err(|e| anyhow::Error::new(SsrfBlockedError(e.to_string())))?;
    let parsed = Url::parse(raw_url.trim()).context("Invalid URL")?;
    let host = parsed
        .host_str()
        .context("URL is missing a host")?
        .trim_start_matches('[')
        .trim_end_matches(']');
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_blocked_metadata_ip(ip) {
            return Err(anyhow::Error::new(SsrfBlockedError(
                "Proxy target is in a blocked cloud metadata / link-local range".to_string(),
            )));
        }
        return Ok(());
    }
    let port = parsed.port_or_known_default().unwrap_or(80);
    if let Ok(resolved) = tokio::net::lookup_host((host, port)).await {
        let addrs: Vec<SocketAddr> = resolved.collect();
        reject_blocked_metadata_addrs(&addrs)?;
    }
    Ok(())
}

/// Custom DNS resolver that enforces cloud metadata IP blocking on resolved addresses
/// (preventing DNS-rebinding bypasses of `reject_cloud_metadata_url`).
#[derive(Debug, Default)]
struct MetadataSafeDnsResolver;

impl Resolve for MetadataSafeDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .collect();
            for addr in &addrs {
                if is_blocked_metadata_ip(addr.ip()) {
                    return Err(Box::new(SsrfBlockedError(
                        "Resolved address is in a blocked cloud metadata / link-local range"
                            .to_string(),
                    ))
                        as Box<dyn std::error::Error + Send + Sync>);
                }
            }
            let iter: Addrs = Box::new(addrs.into_iter());
            Ok(iter)
        })
    }
}

fn reject_cloud_metadata_host_and_ip(parsed: &Url) -> Result<()> {
    let host = parsed
        .host_str()
        .context("URL is missing a host")?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();

    if matches!(
        host.as_str(),
        "169.254.169.254"
            | "169.254.170.2"
            | "100.100.100.200"
            | "metadata"
            | "metadata.google.internal"
            | "metadata.goog"
            | "instance-data"
            | "instance-data.ec2.internal"
            | "metadata.tencentyun.com"
            | "fd00:ec2::254"
    ) {
        bail!("Requests to cloud metadata endpoints are blocked");
    }

    if let Ok(ip) = host.parse::<IpAddr>()
        && is_blocked_metadata_ip(ip)
    {
        bail!("Requests to cloud metadata / link-local addresses are blocked");
    }

    Ok(())
}

/// Rejects URLs targeting cloud instance metadata endpoints (AWS/GCP/Azure/OpenStack/Alibaba/Tencent)
/// or non-HTTP(S) schemes while still allowing normal homelab LAN/Docker addresses.
pub fn reject_cloud_metadata_url(raw_url: &str) -> Result<()> {
    let parsed = Url::parse(raw_url.trim()).context("Invalid URL")?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => bail!("Unsupported URL scheme '{other}'; expected http or https"),
    }
    reject_cloud_metadata_host_and_ip(&parsed)
}

/// Rejects explicit proxy URLs targeting cloud instance metadata endpoints while allowing
/// HTTP/HTTPS and SOCKS4/SOCKS5 proxy schemes (e.g. Gluetun / VPN containers).
pub fn reject_cloud_metadata_proxy_url(raw_url: &str) -> Result<()> {
    let parsed = Url::parse(raw_url.trim()).context("Invalid proxy URL")?;
    match parsed.scheme() {
        "http" | "https" | "socks4" | "socks4a" | "socks5" | "socks5h" => {}
        other => {
            bail!(
                "Unsupported proxy scheme '{other}'; expected http, https, socks4, socks5, or socks5h"
            )
        }
    }
    reject_cloud_metadata_host_and_ip(&parsed)
}

/// Validate and normalize an integration base URL: trims whitespace and trailing slashes,
/// substitutes `default_url` when empty, enforces cloud metadata SSRF blocking, and rejects
/// query strings or fragments that would corrupt appended API paths.
pub fn validate_base_url(raw: &str, default_url: &str) -> Result<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let clean = if trimmed.is_empty() {
        default_url.trim().trim_end_matches('/').to_string()
    } else {
        trimmed.to_string()
    };
    reject_cloud_metadata_url(&clean)?;
    let parsed = Url::parse(&clean).context("Invalid base URL")?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("Base URL must not contain embedded credentials");
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        bail!("Base URL must not contain a query string or fragment");
    }
    Ok(clean)
}

/// Serde helper that treats explicit JSON `null` identically to a missing field for `Default` types.
pub(crate) fn deserialize_null_default<'de, D, T>(
    deserializer: D,
) -> std::result::Result<T, D::Error>
where
    T: Default + serde::Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    let opt = <Option<T> as serde::Deserialize>::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}

/// Returns true iff both URLs parse cleanly and share the exact same scheme, host, and effective port.
/// Used to prevent test endpoints from sending stored encrypted secrets to an overridden destination host.
pub fn same_url_origin(a: &str, b: &str) -> bool {
    let (Ok(ua), Ok(ub)) = (Url::parse(a.trim()), Url::parse(b.trim())) else {
        return false;
    };
    if !matches!(ua.scheme(), "http" | "https")
        || ua.host_str().is_none()
        || ub.host_str().is_none()
    {
        return false;
    }
    let host_a = ua
        .host_str()
        .map(|h| h.trim_end_matches('.').to_ascii_lowercase());
    let host_b = ub
        .host_str()
        .map(|h| h.trim_end_matches('.').to_ascii_lowercase());
    ua.scheme().eq_ignore_ascii_case(ub.scheme())
        && host_a == host_b
        && ua.port_or_known_default() == ub.port_or_known_default()
}

/// Redact sensitive key=value pairs in an `additional_params` string (e.g. `&passkey=secret&freeleech=1`).
pub fn redact_additional_params(raw: &str) -> String {
    raw.split('&')
        .filter(|part| !part.trim().is_empty())
        .map(|part| {
            if let Some((k, _)) = part.split_once('=') {
                let kl = k.trim().to_ascii_lowercase();
                if SENSITIVE_QUERY_KEYS.contains(&kl.as_str()) {
                    format!("{}=REDACTED", k.trim())
                } else {
                    part.to_string()
                }
            } else {
                part.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// Redact credentials, path-embedded webhook/bot tokens, and sensitive query parameters from a URL.
pub fn redact_url_secrets(raw: &str) -> String {
    let Ok(mut parsed) = Url::parse(raw.trim()) else {
        return "[unparseable URL redacted]".to_string();
    };
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);

    // Redact Discord webhook tokens (`/api/webhooks/{id}/{token}`) and Telegram bot tokens (`/bot{token}/...`).
    if let Some(segments) = parsed
        .path_segments()
        .map(|it| it.map(str::to_string).collect::<Vec<_>>())
    {
        let mut modified = false;
        let mut next_segs = segments.clone();
        for (i, seg) in segments.iter().enumerate() {
            if seg.starts_with("bot") && seg.len() > 3 && seg.contains(':') {
                next_segs[i] = "botREDACTED".to_string();
                modified = true;
            }
        }
        if segments.len() >= 4
            && segments[0].eq_ignore_ascii_case("api")
            && segments[1].eq_ignore_ascii_case("webhooks")
        {
            next_segs[3] = "REDACTED".to_string();
            modified = true;
        } else if segments.len() >= 5
            && segments[0].eq_ignore_ascii_case("api")
            && segments[1].len() >= 2
            && segments[1].as_bytes()[0].eq_ignore_ascii_case(&b'v')
            && segments[1][1..].bytes().all(|b| b.is_ascii_digit())
            && segments[2].eq_ignore_ascii_case("webhooks")
        {
            next_segs[4] = "REDACTED".to_string();
            modified = true;
        } else if segments.len() >= 4
            && segments[0].eq_ignore_ascii_case("services")
            && segments[1].len() > 1
            && segments[2].len() > 1
            && segments[1].starts_with(['T', 't'])
            && segments[2].starts_with(['B', 'b'])
        {
            next_segs[3] = "REDACTED".to_string();
            modified = true;
        }
        if modified {
            parsed.set_path(&format!("/{}", next_segs.join("/")));
        }
    }

    let is_magnet = parsed.scheme().eq_ignore_ascii_case("magnet");
    let pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .map(|(k, v)| {
            let lower = k.to_ascii_lowercase();
            if SENSITIVE_QUERY_KEYS.contains(&lower.as_str()) {
                (k.into_owned(), "REDACTED".to_string())
            } else if is_magnet && lower == "tr" {
                (k.into_owned(), redact_url_secrets(&v))
            } else {
                (k.into_owned(), v.into_owned())
            }
        })
        .collect();

    if pairs.is_empty() {
        parsed.set_query(None);
    } else {
        let mut ser = parsed.query_pairs_mut();
        ser.clear();
        for (k, v) in pairs {
            ser.append_pair(&k, &v);
        }
    }

    if let Some(frag) = parsed.fragment().map(str::to_string)
        && frag.contains('=')
    {
        let redacted_frag = redact_additional_params(&frag);
        parsed.set_fragment(Some(&redacted_frag));
    }

    parsed.to_string()
}

/// Redact any embedded URLs (`http://`, `https://`, `magnet:`, `socks4(a)://`, `socks5(h)://`,
/// `postgres(ql)://`) inside free-form prose (e.g. error bodies) while preserving surrounding
/// diagnostic text verbatim.
pub fn redact_urls_in_text(raw: &str) -> String {
    const URL_SCHEMES: &[&str] = &[
        "https://",
        "http://",
        "magnet:",
        "socks5h://",
        "socks5://",
        "socks4a://",
        "socks4://",
        "postgresql://",
        "postgres://",
    ];

    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    let bytes = raw.as_bytes();
    while i < bytes.len() {
        let rest = &raw[i..];
        let boundary_ok =
            i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_');
        let matched_scheme = boundary_ok
            && URL_SCHEMES.iter().any(|scheme| {
                rest.len() >= scheme.len()
                    && rest.is_char_boundary(scheme.len())
                    && rest[..scheme.len()].eq_ignore_ascii_case(scheme)
            });
        if matched_scheme {
            let mut end = i;
            while end < bytes.len() {
                let b = bytes[end];
                if b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b'<' | b'>' | b'`') {
                    break;
                }
                end += 1;
            }
            let mut token_end = end;
            while token_end > i
                && matches!(bytes[token_end - 1], b',' | b';' | b')' | b'.' | b'!')
            {
                token_end -= 1;
            }
            let candidate_end = if token_end > i { token_end } else { end };
            out.push_str(&redact_url_secrets(&raw[i..candidate_end]));
            out.push_str(&raw[candidate_end..end]);
            i = end;
        } else {
            let ch = rest.chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn match_case_insensitive_prefix(
    text: &str,
    bytes: &[u8],
    offset: usize,
    prefix: &str,
) -> Option<usize> {
    let rest = &text[offset..];
    let plen = prefix.len();
    if rest.len() >= plen
        && rest.is_char_boundary(plen)
        && rest[..plen].eq_ignore_ascii_case(prefix)
    {
        let boundary_ok =
            offset == 0 || (!bytes[offset - 1].is_ascii_alphanumeric() && bytes[offset - 1] != b'_');
        boundary_ok.then_some(plen)
    } else {
        None
    }
}

fn redact_cookie_pairs(raw_value: &str) -> String {
    raw_value
        .split(';')
        .map(|part| {
            let trimmed_start = part.trim_start();
            let leading = &part[..part.len() - trimmed_start.len()];
            if let Some((name, val)) = trimmed_start.split_once('=') {
                if val.trim().is_empty() {
                    part.to_string()
                } else {
                    format!("{leading}{name}=REDACTED")
                }
            } else if trimmed_start.trim().is_empty() {
                part.to_string()
            } else {
                format!("{leading}REDACTED")
            }
        })
        .collect::<Vec<_>>()
        .join(";")
}

/// Redact embedded URL secrets as well as common auth headers, cookies, bearer/basic tokens,
/// webhook signatures, and sensitive key=value secrets inside free-form log/error text.
pub fn redact_secrets_in_text(raw: &str) -> String {
    let url_redacted = redact_urls_in_text(raw);
    let mut out = String::with_capacity(url_redacted.len());
    let bytes = url_redacted.as_bytes();
    let mut i = 0;

    // Prefixes followed by a single secret token value up to whitespace or delimiter.
    const TOKEN_PREFIXES: &[&str] = &[
        "bearer ",
        "basic ",
        "x-api-key:",
        "x-plex-token:",
        "x-emby-token:",
        "x-gotify-key:",
        "x-marquee-signature-256:",
        "trakt-api-key:",
        "marquee_v2_session=",
        "apikey=",
        "api_key=",
        "passkey=",
        "client_secret=",
        "refresh_token=",
        "access_token=",
        "password=",
    ];

    while i < bytes.len() {
        let rest = &url_redacted[i..];

        // 1. Authorization header: preserve `Bearer`/`Basic` scheme label via the token prefix
        //    matcher on the next iteration, and redact any other scheme/raw value completely.
        if let Some(plen) = match_case_insensitive_prefix(&url_redacted, bytes, i, "authorization:")
        {
            out.push_str(&rest[..plen]);
            i += plen;
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                out.push(bytes[i] as char);
                i += 1;
            }
            let after = &url_redacted[i..];
            let starts_with_known_scheme = (after.len() >= 7
                && after.is_char_boundary(7)
                && after[..7].eq_ignore_ascii_case("bearer "))
                || (after.len() >= 6
                    && after.is_char_boundary(6)
                    && after[..6].eq_ignore_ascii_case("basic "));
            if starts_with_known_scheme {
                continue;
            }
            if i < bytes.len() && matches!(bytes[i], b'"' | b'\'') {
                let quote = bytes[i];
                out.push(quote as char);
                i += 1;
                let after_q = &url_redacted[i..];
                if (after_q.len() >= 7
                    && after_q.is_char_boundary(7)
                    && after_q[..7].eq_ignore_ascii_case("bearer "))
                    || (after_q.len() >= 6
                        && after_q.is_char_boundary(6)
                        && after_q[..6].eq_ignore_ascii_case("basic "))
                {
                    continue;
                }
                let tok_start = i;
                while i < bytes.len() && bytes[i] != quote && !matches!(bytes[i], b'\r' | b'\n') {
                    i += 1;
                }
                if i > tok_start {
                    out.push_str("REDACTED");
                }
                if i < bytes.len() && bytes[i] == quote {
                    out.push(quote as char);
                    i += 1;
                }
            } else {
                let tok_start = i;
                while i < bytes.len()
                    && !matches!(
                        bytes[i],
                        b'\r' | b'\n' | b',' | b';' | b'"' | b'\'' | b')' | b'}' | b']'
                    )
                {
                    i += 1;
                }
                if i > tok_start {
                    out.push_str("REDACTED");
                }
            }
            continue;
        }

        // 2. Set-Cookie header: redact the cookie value before attributes (`; Path=/; HttpOnly`).
        if let Some(plen) = match_case_insensitive_prefix(&url_redacted, bytes, i, "set-cookie:") {
            out.push_str(&rest[..plen]);
            i += plen;
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                out.push(bytes[i] as char);
                i += 1;
            }
            let quote = (i < bytes.len() && matches!(bytes[i], b'"' | b'\'')).then(|| {
                let q = bytes[i];
                out.push(q as char);
                i += 1;
                q
            });
            let tok_start = i;
            while i < bytes.len()
                && !matches!(
                    bytes[i],
                    b'\r' | b'\n' | b';' | b',' | b')' | b'}' | b']'
                )
                && quote.map_or(!matches!(bytes[i], b'"' | b'\''), |q| bytes[i] != q)
            {
                i += 1;
            }
            let seg = &url_redacted[tok_start..i];
            if let Some((name, val)) = seg.split_once('=') {
                out.push_str(name);
                out.push('=');
                if !val.trim().is_empty() {
                    out.push_str("REDACTED");
                }
            } else if !seg.trim().is_empty() {
                out.push_str("REDACTED");
            }
            if let Some(q) = quote
                && i < bytes.len()
                && bytes[i] == q
            {
                out.push(q as char);
                i += 1;
            }
            continue;
        }

        // 3. Cookie header: redact all cookie values in the header.
        if let Some(plen) = match_case_insensitive_prefix(&url_redacted, bytes, i, "cookie:") {
            out.push_str(&rest[..plen]);
            i += plen;
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                out.push(bytes[i] as char);
                i += 1;
            }
            if i < bytes.len() && matches!(bytes[i], b'"' | b'\'') {
                let q = bytes[i];
                out.push(q as char);
                i += 1;
                let tok_start = i;
                while i < bytes.len() && bytes[i] != q && !matches!(bytes[i], b'\r' | b'\n') {
                    i += 1;
                }
                out.push_str(&redact_cookie_pairs(&url_redacted[tok_start..i]));
                if i < bytes.len() && bytes[i] == q {
                    out.push(q as char);
                    i += 1;
                }
            } else {
                let tok_start = i;
                while i < bytes.len()
                    && !matches!(
                        bytes[i],
                        b'\r' | b'\n' | b',' | b'"' | b'\'' | b')' | b'}' | b']'
                    )
                {
                    i += 1;
                }
                out.push_str(&redact_cookie_pairs(&url_redacted[tok_start..i]));
            }
            continue;
        }

        let matched_prefix = TOKEN_PREFIXES
            .iter()
            .find_map(|prefix| match_case_insensitive_prefix(&url_redacted, bytes, i, prefix));

        if let Some(plen) = matched_prefix {
            out.push_str(&rest[..plen]);
            i += plen;
            // Preserve optional whitespace after `:` / `=` before the token.
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                out.push(bytes[i] as char);
                i += 1;
            }
            if i < bytes.len() && matches!(bytes[i], b'"' | b'\'') {
                let q = bytes[i];
                out.push(q as char);
                i += 1;
                let tok_start = i;
                while i < bytes.len() && bytes[i] != q && !matches!(bytes[i], b'\r' | b'\n') {
                    i += 1;
                }
                if i > tok_start {
                    out.push_str("REDACTED");
                }
                if i < bytes.len() && bytes[i] == q {
                    out.push(q as char);
                    i += 1;
                }
            } else {
                let tok_start = i;
                while i < bytes.len()
                    && !bytes[i].is_ascii_whitespace()
                    && !matches!(
                        bytes[i],
                        b'"' | b'\'' | b';' | b',' | b'&' | b')' | b'}' | b']'
                    )
                {
                    i += 1;
                }
                if i > tok_start {
                    out.push_str("REDACTED");
                }
            }
        } else {
            let ch = rest.chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }

    out
}

/// Read an HTTP response body into bytes with strict `max_bytes` enforcement.
pub async fn read_limited_bytes(mut res: reqwest::Response, max_bytes: usize) -> Result<Vec<u8>> {
    if let Some(len) = res.content_length()
        && len > max_bytes as u64
    {
        bail!("Upstream HTTP response ({len} bytes) exceeded {max_bytes}-byte limit");
    }
    let cap = res
        .content_length()
        .and_then(|l| usize::try_from(l).ok())
        .map(|l| l.min(max_bytes))
        .unwrap_or(0);
    let mut buf = Vec::with_capacity(cap);
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|e| e.without_url())
        .context("Failed reading upstream HTTP response body")?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            bail!("Upstream HTTP response exceeded {max_bytes}-byte streaming limit");
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// Read a bounded UTF-8 text response body.
pub async fn read_limited_text(res: reqwest::Response, max_bytes: usize) -> Result<String> {
    let bytes = read_limited_bytes(res, max_bytes).await?;
    String::from_utf8(bytes).context("Upstream HTTP response was not valid UTF-8")
}

/// Read and deserialize a bounded JSON response body.
pub async fn read_limited_json<T: DeserializeOwned>(
    res: reqwest::Response,
    max_bytes: usize,
) -> Result<T> {
    let bytes = read_limited_bytes(res, max_bytes).await?;
    serde_json::from_slice(&bytes).context("Invalid upstream JSON response")
}

/// Hash a sensitive string with SHA-256 (for cache keys without retaining raw secrets).
pub fn cache_secret_digest(raw: &str) -> String {
    let mut h = Sha256::new();
    h.update(raw.as_bytes());
    hex::encode(h.finalize())
}

/// Shared outbound HTTP client factory supporting:
/// - Connection pool & TLS session reuse across cached `reqwest::Client` handles
/// - Standard `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` (including SOCKS5 for Gluetun/VPN)
/// - Automatic loading of custom CA certificates (`.pem` / `.crt`) from `$CONFIG_DIR/certs/`
/// - Per-integration TLS verification override and bounded session/cookie cache
#[derive(Debug, Clone)]
pub struct HttpClientFactory {
    certs_dir: PathBuf,
    custom_certs: Vec<Certificate>,
    loaded_cert_files: Vec<String>,
    cached_default_redirects: Option<Client>,
    cached_default_no_redirects: Option<Client>,
    cached_insecure_redirects: Option<Client>,
    cached_insecure_no_redirects: Option<Client>,
    proxy_clients: Cache<(bool, bool, String), Client>,
    session_cache: Cache<String, String>,
    long_session_cache: Cache<String, String>,
    long_session_locks: Cache<String, Arc<tokio::sync::Mutex<()>>>,
}

impl Default for HttpClientFactory {
    fn default() -> Self {
        Self::new_default()
    }
}

impl HttpClientFactory {
    /// Construct a default factory with no custom CA directory on disk (useful in tests).
    pub fn new_default() -> Self {
        Self::init(PathBuf::new(), Vec::new(), Vec::new())
    }

    pub fn from_config_dir(config_dir: &Path) -> Self {
        let certs_dir = config_dir.join("certs");
        let (custom_certs, loaded_cert_files) = load_custom_certs(&certs_dir);
        if !loaded_cert_files.is_empty() {
            tracing::info!(
                count = loaded_cert_files.len(),
                files = ?loaded_cert_files,
                "loaded custom CA certificates"
            );
        }
        Self::init(certs_dir, custom_certs, loaded_cert_files)
    }

    fn init(
        certs_dir: PathBuf,
        custom_certs: Vec<Certificate>,
        loaded_cert_files: Vec<String>,
    ) -> Self {
        let mut factory = Self {
            certs_dir,
            custom_certs,
            loaded_cert_files,
            cached_default_redirects: None,
            cached_default_no_redirects: None,
            cached_insecure_redirects: None,
            cached_insecure_no_redirects: None,
            proxy_clients: Cache::builder()
                .max_capacity(32)
                .time_to_idle(Duration::from_secs(1800))
                .build(),
            session_cache: Cache::builder()
                .max_capacity(256)
                .time_to_live(Duration::from_secs(20 * 60))
                .build(),
            long_session_cache: Cache::builder()
                .max_capacity(64)
                .time_to_live(Duration::from_secs(24 * 3600))
                .build(),
            long_session_locks: Cache::builder()
                .max_capacity(64)
                .time_to_idle(Duration::from_secs(3600))
                .build(),
        };
        factory.cached_default_redirects = factory.build_fresh(false, None, true).ok();
        factory.cached_default_no_redirects = factory.build_fresh(false, None, false).ok();
        factory.cached_insecure_redirects = factory.build_fresh(true, None, true).ok();
        factory.cached_insecure_no_redirects = factory.build_fresh(true, None, false).ok();
        factory
    }

    pub fn certs_dir(&self) -> &Path {
        &self.certs_dir
    }

    pub fn loaded_cert_files(&self) -> &[String] {
        &self.loaded_cert_files
    }

    pub async fn cached_session_get(&self, key: &str) -> Option<String> {
        self.session_cache.get(key).await
    }

    pub async fn cached_session_put(&self, key: String, value: String) {
        self.session_cache.insert(key, value).await;
    }

    pub async fn cached_session_invalidate(&self, key: &str) {
        self.session_cache.invalidate(key).await;
    }

    /// Atomically invalidate a cached session token only if the stored value matches `expected`,
    /// preventing concurrent 401 responders from evicting a newly refreshed token.
    pub async fn cached_session_invalidate_if_matches(&self, key: &str, expected: &str) -> bool {
        let res = self
            .session_cache
            .entry_by_ref(key)
            .and_compute_with(|maybe_entry| {
                ready(match maybe_entry {
                    Some(entry) if entry.value() == expected => Op::Remove,
                    _ => Op::Nop,
                })
            })
            .await;
        matches!(res, CompResult::Removed(_))
    }

    pub async fn cached_long_session_get(&self, key: &str) -> Option<String> {
        self.long_session_cache.get(key).await
    }

    pub async fn cached_long_session_put(&self, key: String, value: String) {
        self.long_session_cache.insert(key, value).await;
    }

    pub async fn cached_long_session_invalidate(&self, key: &str) {
        self.long_session_cache.invalidate(key).await;
    }

    /// Returns a shared per-key single-flight mutex owned by this `HttpClientFactory` so
    /// concurrent short-lived clients (e.g. `SettingsService::tvdb_client()`) coalesce logins.
    pub async fn long_session_lock(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.long_session_locks
            .get_with(key.to_string(), async {
                Arc::new(tokio::sync::Mutex::new(()))
            })
            .await
    }

    /// Atomically invalidate a long-TTL cached token (e.g. TVDB v4 JWT) only if it matches `expected`.
    pub async fn cached_long_session_invalidate_if_matches(
        &self,
        key: &str,
        expected: &str,
    ) -> bool {
        let res = self
            .long_session_cache
            .entry_by_ref(key)
            .and_compute_with(|maybe_entry| {
                ready(match maybe_entry {
                    Some(entry) if entry.value() == expected => Op::Remove,
                    _ => Op::Nop,
                })
            })
            .await;
        matches!(res, CompResult::Removed(_))
    }

    pub fn build(&self, allow_insecure_tls: bool, explicit_proxy: Option<&str>) -> Result<Client> {
        let clean_proxy = explicit_proxy.map(str::trim).filter(|s| !s.is_empty());
        if clean_proxy.is_none() {
            let cached = if allow_insecure_tls {
                self.cached_insecure_redirects.as_ref()
            } else {
                self.cached_default_redirects.as_ref()
            };
            if let Some(client) = cached {
                return Ok(client.clone());
            }
        }
        self.build_fresh(allow_insecure_tls, clean_proxy, true)
    }

    /// Builds (or returns a cached) outbound HTTP client that refuses to follow redirects.
    /// Use for credential-bearing requests (OIDC token exchange, Jellyfin/Emby
    /// password auth, download clients) so secrets are never forwarded across 3xx redirects.
    pub fn build_no_redirects(
        &self,
        allow_insecure_tls: bool,
        explicit_proxy: Option<&str>,
    ) -> Result<Client> {
        let clean_proxy = explicit_proxy.map(str::trim).filter(|s| !s.is_empty());
        if clean_proxy.is_none() {
            let cached = if allow_insecure_tls {
                self.cached_insecure_no_redirects.as_ref()
            } else {
                self.cached_default_no_redirects.as_ref()
            };
            if let Some(client) = cached {
                return Ok(client.clone());
            }
        }
        self.build_fresh(allow_insecure_tls, clean_proxy, false)
    }

    /// Async lookup that also caches explicit-proxy clients safely.
    pub async fn get_or_build_no_redirects(
        &self,
        allow_insecure_tls: bool,
        explicit_proxy: Option<&str>,
    ) -> Result<Client> {
        let Some(proxy_str) = explicit_proxy.map(str::trim).filter(|s| !s.is_empty()) else {
            return self.build_no_redirects(allow_insecure_tls, None);
        };
        reject_cloud_metadata_proxy_url(proxy_str)
            .context("Explicit proxy URL failed SSRF validation")?;
        let key = (allow_insecure_tls, false, cache_secret_digest(proxy_str));
        self.proxy_clients
            .try_get_with(key, async { self.build_fresh(allow_insecure_tls, Some(proxy_str), false) })
            .await
            .map_err(|arc_err| anyhow::anyhow!("{arc_err}"))
    }

    fn build_fresh(
        &self,
        allow_insecure_tls: bool,
        explicit_proxy: Option<&str>,
        follow_redirects: bool,
    ) -> Result<Client> {
        let redirect_policy = if follow_redirects {
            reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 10 {
                    return attempt.error("Too many redirects");
                }
                if let Err(err) = reject_cloud_metadata_url(attempt.url().as_str()) {
                    return attempt.error(SsrfBlockedError(err.to_string()));
                }
                attempt.follow()
            })
        } else {
            reqwest::redirect::Policy::none()
        };

        let mut builder = Client::builder()
            .user_agent(format!("Marquee/{}", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(20))
            .connect_timeout(Duration::from_secs(10))
            .dns_resolver(Arc::new(MetadataSafeDnsResolver))
            .redirect(redirect_policy);

        for cert in &self.custom_certs {
            builder = builder.add_root_certificate(cert.clone());
        }

        if allow_insecure_tls {
            builder = builder.danger_accept_invalid_certs(true);
        }

        if let Some(proxy_url) = explicit_proxy.map(str::trim).filter(|s| !s.is_empty()) {
            reject_cloud_metadata_proxy_url(proxy_url)
                .context("Explicit proxy URL failed SSRF validation")?;
            let proxy = Proxy::all(proxy_url)
                .map_err(|e| e.without_url())
                .context("Invalid outbound proxy URL")?;
            builder = builder.proxy(proxy);
        } else {
            // Never allow ambient HTTP_PROXY/HTTPS_PROXY/ALL_PROXY env vars to hijack
            // direct/LAN clients (media servers, download clients, or indexers with use_proxy = false).
            builder = builder.no_proxy();
        }

        builder.build().context("Failed to build outbound HTTP client")
    }

    pub fn default_client(&self) -> Result<Client> {
        self.build(false, None)
    }
}

/// Returns the first configured outbound proxy URL from `ALL_PROXY`, `HTTPS_PROXY`, or `HTTP_PROXY`
/// (upper or lower case) when non-empty.
pub fn configured_env_proxy_url() -> Option<String> {
    for key in [
        "ALL_PROXY",
        "all_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn load_custom_certs(certs_dir: &Path) -> (Vec<Certificate>, Vec<String>) {
    let mut certs = Vec::new();
    let mut names = Vec::new();

    let Ok(entries) = std::fs::read_dir(certs_dir) else {
        return (certs, names);
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);

        if !matches!(ext.as_deref(), Some("pem" | "crt" | "cer")) {
            continue;
        }

        match std::fs::read(&path) {
            Ok(bytes) => {
                // Support both PEM bundles (multiple certs per file) and single DER/PEM certs.
                match Certificate::from_pem_bundle(&bytes) {
                    Ok(bundle) if !bundle.is_empty() => {
                        certs.extend(bundle);
                        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                            names.push(name.to_string());
                        }
                    }
                    _ => match Certificate::from_pem(&bytes)
                        .or_else(|_| Certificate::from_der(&bytes))
                    {
                        Ok(cert) => {
                            certs.push(cert);
                            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                                names.push(name.to_string());
                            }
                        }
                        Err(err) => {
                            tracing::warn!(
                                path = %path.display(),
                                error = ?err,
                                "skipping invalid CA certificate file"
                            );
                        }
                    },
                }
            }
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = ?err,
                    "failed to read CA certificate file"
                );
            }
        }
    }

    (certs, names)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn blocks_cloud_metadata_ips_and_allows_lan_ips() {
        assert!(is_blocked_metadata_ip(IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254))));
        assert!(is_blocked_metadata_ip(IpAddr::V4(Ipv4Addr::new(100, 100, 100, 200))));
        assert!(is_blocked_metadata_ip(IpAddr::V4(Ipv4Addr::UNSPECIFIED)));
        assert!(is_blocked_metadata_ip(IpAddr::V4(Ipv4Addr::BROADCAST)));
        assert!(is_blocked_metadata_ip(IpAddr::V6(Ipv6Addr::new(
            0xfe80, 0, 0, 0, 0, 0, 0, 1
        ))));
        assert!(is_blocked_metadata_ip(IpAddr::V6(Ipv6Addr::new(
            0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254
        ))));
        // NAT64 64:ff9b::169.254.169.254
        assert!(is_blocked_metadata_ip(IpAddr::V6(Ipv6Addr::new(
            0x0064, 0xff9b, 0, 0, 0, 0, 0xa9fe, 0xa9fe
        ))));
        // Local-use NAT64 64:ff9b:1::169.254.169.254
        assert!(is_blocked_metadata_ip(IpAddr::V6(Ipv6Addr::new(
            0x0064, 0xff9b, 0x0001, 0, 0, 0, 0xa9fe, 0xa9fe
        ))));
        // 6to4 2002:a9fe:a9fe::1
        assert!(is_blocked_metadata_ip(IpAddr::V6(Ipv6Addr::new(
            0x2002, 0xa9fe, 0xa9fe, 0, 0, 0, 0, 1
        ))));
        // Deprecated IPv4-compatible ::169.254.169.254 (::1 loopback stays allowed)
        assert!(is_blocked_metadata_ip(IpAddr::V6(Ipv6Addr::new(
            0, 0, 0, 0, 0, 0, 0xa9fe, 0xa9fe
        ))));
        assert!(!is_blocked_metadata_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)));
        // Teredo 2001:0000:: embedding inverted 169.254.169.254 (~0xa9fe = 0x5601)
        assert!(is_blocked_metadata_ip(IpAddr::V6(Ipv6Addr::new(
            0x2001, 0x0000, 0, 0, 0, 0, 0x5601, 0x5601
        ))));

        // Standard homelab LAN / localhost remain allowed
        assert!(!is_blocked_metadata_ip(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))));
        assert!(!is_blocked_metadata_ip(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50))));
        assert!(!is_blocked_metadata_ip(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5))));
    }

    #[test]
    fn rejects_metadata_urls_and_checks_origin_equality() {
        assert!(reject_cloud_metadata_url("http://169.254.169.254/latest/meta-data/").is_err());
        assert!(reject_cloud_metadata_url("http://metadata.google.internal/").is_err());
        assert!(reject_cloud_metadata_url("http://metadata/").is_err());
        assert!(reject_cloud_metadata_url("file:///etc/passwd").is_err());
        assert!(reject_cloud_metadata_url("http://192.168.1.50:8080/api").is_ok());

        assert!(same_url_origin(
            "HTTPS://Sonarr.local./api",
            "https://sonarr.local:443/other"
        ));
        assert!(!same_url_origin(
            "http://sonarr.local:8989",
            "http://sonarr.local:8990"
        ));
        assert!(!same_url_origin("file:///a", "file:///b"));

        let factory = HttpClientFactory::new_default();
        assert!(factory.build_no_redirects(false, Some("socks5h://127.0.0.1:1080")).is_ok());
        assert!(factory.build_no_redirects(false, Some("socks5://169.254.169.254:1080")).is_err());
        assert!(factory.build_no_redirects(false, Some("file:///etc/passwd")).is_err());
    }

    #[test]
    fn redacts_url_and_param_secrets() {
        assert_eq!(
            redact_url_secrets("https://user:secret@indexer.example/api?t=search&apikey=abc123&q=dune"),
            "https://indexer.example/api?t=search&apikey=REDACTED&q=dune"
        );
        assert_eq!(
            redact_url_secrets("https://discord.com/api/webhooks/12345/secret-token-xyz"),
            "https://discord.com/api/webhooks/12345/REDACTED"
        );
        assert_eq!(
            redact_url_secrets("https://discord.com/api/v10/webhooks/12345/secret-token-xyz"),
            "https://discord.com/api/v10/webhooks/12345/REDACTED"
        );
        assert_eq!(
            redact_url_secrets("https://api.telegram.org/bot12345:AAZZ/sendMessage"),
            "https://api.telegram.org/botREDACTED/sendMessage"
        );
        let slack_url = format!(
            "https://hooks.slack.com/services/{}/{}/{}",
            "T00000000", "B00000000", "placeholder_token_value"
        );
        assert_eq!(
            redact_url_secrets(&slack_url),
            "https://hooks.slack.com/services/T00000000/B00000000/REDACTED"
        );
        assert_eq!(
            redact_url_secrets("not a valid url with secret=1"),
            "[unparseable URL redacted]"
        );
        assert_eq!(
            redact_additional_params("&passkey=supersecret&freeleech=1"),
            "passkey=REDACTED&freeleech=1"
        );
        assert_eq!(
            redact_urls_in_text("Invalid token for https://discord.com/api/v10/webhooks/1/SECRET!"),
            "Invalid token for https://discord.com/api/v10/webhooks/1/REDACTED!"
        );
        assert_eq!(
            redact_secrets_in_text(
                "Authorization: Bearer tok_secret_123, X-Api-Key: key_abc, Cookie: marquee_v2_session=sess_xyz; theme=dark"
            ),
            "Authorization: Bearer REDACTED, X-Api-Key: REDACTED, Cookie: marquee_v2_session=REDACTED; theme=REDACTED"
        );
        assert_eq!(
            redact_secrets_in_text("failed calling https://idx.local/api?apikey=123 with Basic dXNlcjpwYXNz"),
            "failed calling https://idx.local/api?apikey=REDACTED with Basic REDACTED"
        );
        assert_eq!(
            redact_url_secrets("https://app.example/callback#access_token=secret123&state=abc"),
            "https://app.example/callback#access_token=REDACTED&state=abc"
        );
        let redacted_magnet = redact_url_secrets(
            "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&tr=https%3A%2F%2Ftracker.example%2Fannounce%3Fpasskey%3Dmysecret"
        );
        assert!(!redacted_magnet.contains("mysecret"));
        assert!(redacted_magnet.contains("REDACTED"));

        // Wave 4: extended URL schemes (magnet, socks4/4a/5/5h, postgres/postgresql),
        // tracker query keys, and header / key-value secret redaction.
        let tracker_url = "https://tracker.example/dl?dlkey=d1&rss_key=r2&download_key=k3&signature=s4&hmac=h5&pid=p6&ok=1";
        let redacted_tracker = redact_url_secrets(tracker_url);
        for leaked in ["d1", "r2", "k3", "s4", "h5", "p6"] {
            assert!(!redacted_tracker.contains(leaked), "leaked {leaked} in {redacted_tracker}");
        }
        assert!(redacted_tracker.contains("ok=1"));

        let prose = "connect error postgres://pguser:pgpass@db.local:5432/marquee and postgresql://u:p@db2/app via socks5h://pxu:pxp@gluetun:1080 socks5://a:b@h:1 socks4://a:b@h:1 socks4a://a:b@h:1 magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&tr=https%3A%2F%2Ftr.example%2Fann%3Fdlkey%3Dtopsecret";
        let redacted_prose = redact_urls_in_text(prose);
        for leaked in ["pguser", "pgpass", "pxu", "pxp", "topsecret"] {
            assert!(!redacted_prose.contains(leaked), "leaked {leaked} in {redacted_prose}");
        }
        assert!(redacted_prose.contains("postgres://db.local:5432/marquee"));
        assert!(redacted_prose.contains("socks5h://gluetun:1080"));

        let hdrs = "X-Gotify-Key: gkey_999, Authorization: Token custom_tok, Set-Cookie: sid=cookie_sec; Path=/; HttpOnly, X-Marquee-Signature-256: sha256=sig_abc";
        let redacted_hdrs = redact_secrets_in_text(hdrs);
        for leaked in ["gkey_999", "custom_tok", "cookie_sec", "sig_abc"] {
            assert!(!redacted_hdrs.contains(leaked), "leaked {leaked} in {redacted_hdrs}");
        }
        assert!(redacted_hdrs.contains("Path=/; HttpOnly"));

        let kv = "apikey=ak1 api_key=ak2 passkey=pk3 client_secret=\"cs4\" password=pw5&safe=ok";
        let redacted_kv = redact_secrets_in_text(kv);
        for leaked in ["ak1", "ak2", "pk3", "cs4", "pw5"] {
            assert!(!redacted_kv.contains(leaked), "leaked {leaked} in {redacted_kv}");
        }
        assert!(redacted_kv.contains("safe=ok"));
        assert!(redacted_kv.contains("client_secret=\"REDACTED\""));
    }

    #[tokio::test]
    async fn proxy_target_ssrf_blocks_metadata_addrs_and_allows_loopback() {
        let meta_err = reject_blocked_metadata_addrs(&[
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)), 443),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)), 80),
        ])
        .unwrap_err();
        assert!(is_ssrf_blocked_error(meta_err.as_ref()));

        assert!(
            reject_blocked_metadata_addrs(&[SocketAddr::new(
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                8080
            )])
            .is_ok()
        );

        let literal_err = check_proxy_target_ssrf("http://169.254.169.254/latest/meta-data/")
            .await
            .unwrap_err();
        assert!(is_ssrf_blocked_error(literal_err.as_ref()));

        let ipv6_err = check_proxy_target_ssrf("http://[fd00:ec2::254]/latest/")
            .await
            .unwrap_err();
        assert!(is_ssrf_blocked_error(ipv6_err.as_ref()));

        assert!(check_proxy_target_ssrf("http://127.0.0.1:9117/api").await.is_ok());
    }

    #[test]
    fn ssrf_blocks_alternate_ip_encodings_ipv6_mappings_and_non_http_schemes() {
        // Alternate IPv4 encodings for 169.254.169.254, 0.0.0.0, and Alibaba 100.100.100.200
        for blocked in [
            "http://2852039166/latest/meta-data/",       // decimal 169.254.169.254
            "http://0xa9fea9fe/latest/meta-data/",       // hex 169.254.169.254
            "http://0251.0376.0251.0376/latest/",        // octal 169.254.169.254
            "http://169.254.43518/latest/meta-data/",    // 3-part short IPv4
            "http://0.0.0.0/",                           // unspecified IPv4
            "http://0/",                                 // decimal 0.0.0.0
            "http://100.100.100.200/latest/meta-data/",  // Alibaba metadata
            "http://[::ffff:169.254.169.254]/latest/",   // IPv4-mapped IPv6
            "http://[::ffff:a9fe:a9fe]/latest/",         // hex IPv4-mapped IPv6
            "http://[::ffff:0.0.0.0]/",                  // IPv4-mapped unspecified
            "http://[64:ff9b::169.254.169.254]/latest/", // NAT64
            "http://[::169.254.169.254]/latest/",        // IPv4-compatible IPv6
            "http://[fe80::1]/",                         // IPv6 link-local
            "http://[::]/",                              // IPv6 unspecified
            "http://[fd00:ec2::254]/latest/meta-data/",  // AWS IPv6 IMDS
            "http://metadata.google.internal./computeMetadata/v1/", // trailing dot FQDN
            "file:///etc/passwd",
            "gopher://127.0.0.1:70/_GET",
            "ftp://example.com/file",
            "javascript:alert(1)",
        ] {
            assert!(
                reject_cloud_metadata_url(blocked).is_err(),
                "expected SSRF block for {blocked}"
            );
        }

        // Homelab loopback and RFC1918 LAN/Docker addresses remain intentionally permitted
        for allowed in [
            "http://127.0.0.1:8080/api",
            "http://[::1]:8080/api",
            "http://localhost:8080/api",
            "http://192.168.1.50:32400/",
            "http://10.0.0.5:8989/api/v3/system/status",
        ] {
            assert!(
                reject_cloud_metadata_url(allowed).is_ok(),
                "expected homelab address to be allowed: {allowed}"
            );
        }
    }

    #[tokio::test]
    async fn redirect_policy_blocks_302_to_metadata_alternate_encodings_and_file_scheme() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let srv = MockServer::start().await;
        let cases = [
            ("/redir-imds", "http://169.254.169.254/latest/meta-data/"),
            ("/redir-decimal", "http://2852039166/latest/meta-data/"),
            ("/redir-ipv6-mapped", "http://[::ffff:169.254.169.254]/latest/"),
            ("/redir-gcp", "http://metadata.google.internal/"),
        ];
        for (p, loc) in cases {
            Mock::given(method("GET"))
                .and(path(p))
                .respond_with(ResponseTemplate::new(302).insert_header("Location", loc))
                .mount(&srv)
                .await;
        }
        Mock::given(method("GET"))
            .and(path("/redir-file"))
            .respond_with(ResponseTemplate::new(302).insert_header("Location", "file:///etc/passwd"))
            .mount(&srv)
            .await;

        let factory = HttpClientFactory::new_default();
        let follow_client = factory.build(false, None).unwrap();
        for (p, loc) in cases {
            let err = follow_client
                .get(format!("{}{}", srv.uri(), p))
                .send()
                .await
                .expect_err(&format!("302 to {loc} must be blocked"));
            assert!(
                is_ssrf_blocked_error(&err),
                "302 to {loc} must surface SsrfBlockedError, got: {err:?}"
            );
        }

        // Redirects to non-HTTP schemes like file:// are never followed (either refused at 302 or errored).
        match follow_client
            .get(format!("{}/redir-file", srv.uri()))
            .send()
            .await
        {
            Ok(resp) => {
                assert_eq!(resp.status(), reqwest::StatusCode::FOUND);
                assert_eq!(resp.url().scheme(), "http");
            }
            Err(err) => assert!(is_ssrf_blocked_error(&err)),
        }

        // No-redirect client stops at 302 without ever following the Location header
        let no_redir_client = factory.build_no_redirects(false, None).unwrap();
        let resp = no_redir_client
            .get(format!("{}/redir-imds", srv.uri()))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::FOUND);
    }
}
