//! SSRF protection, DNS-rebinding-safe resolver, and base-URL validation helpers.
//!
//! Owns cloud-metadata/link-local IP blocking, `MetadataSafeDnsResolver`, `validate_base_url`,
//! and `same_url_origin`. Does *not* own secret redaction (`http::redact`) or pooled HTTP client
//! construction (`http::mod`).
//! Invariant: blocks link-local/cloud-metadata IPv4/IPv6 (including IPv4-mapped IPv6) at both
//! URL pre-flight and DNS resolution time while permitting operator LAN/Docker hosts.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use anyhow::{Context, Result, bail};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use url::Url;


fn is_blocked_metadata_v4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    (o[0] == 169 && o[1] == 254) // link-local / AWS/GCP/Azure metadata
        || o == [100, 100, 100, 200] // Alibaba metadata
        || o == [192, 0, 0, 192] // Oracle Cloud legacy IMDS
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
            let seg = v6.segments();
            // Full AWS internal ULA `fd00:ec2::/32` (IMDS `::254`, EKS Pod Identity `::23`, etc.)
            if (seg[0] == 0xfd00 && seg[1] == 0x0ec2)
                || (seg[0] & 0xffc0) == 0xfe80
                || v6.is_unspecified()
                || v6.is_multicast()
            {
                return true;
            }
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

/// Pre-flight DNS SSRF check for user-supplied HTTP(S) URLs (and redirect targets).
///
/// Enforces HTTP(S) scheme + cloud metadata hostname/IP blocking, then resolves domain names
/// via `tokio::net::lookup_host` and fails closed with `SsrfBlockedError` if any resolved A/AAAA
/// record belongs to a blocked cloud metadata / link-local / unspecified / multicast range.
pub async fn resolve_and_check_ssrf(raw_url: &str) -> Result<Url> {
    reject_cloud_metadata_url(raw_url)
        .map_err(|e| anyhow::Error::new(SsrfBlockedError(e.to_string())))?;
    let parsed = Url::parse(raw_url.trim()).context("Invalid URL")?;
    let host = parsed
        .host_str()
        .context("URL is missing a host")?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.');
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_blocked_metadata_ip(ip) {
            return Err(anyhow::Error::new(SsrfBlockedError(
                "Target address is in a blocked cloud metadata / link-local range".to_string(),
            )));
        }
        return Ok(parsed);
    }
    let port = parsed.port_or_known_default().unwrap_or(80);
    let resolved = tokio::net::lookup_host((host, port))
        .await
        .map_err(|_| anyhow::anyhow!("Failed to resolve target hostname"))?;
    let addrs: Vec<SocketAddr> = resolved.collect();
    if addrs.is_empty() {
        bail!("Target hostname resolved to no addresses");
    }
    reject_blocked_metadata_addrs(&addrs)?;
    Ok(parsed)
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
pub(super) struct MetadataSafeDnsResolver;

impl Resolve for MetadataSafeDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            if is_blocked_metadata_hostname(&host) {
                return Err(Box::new(SsrfBlockedError(
                    "Requests to cloud metadata endpoints are blocked".to_string(),
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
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

/// Custom DNS resolver for public-origin fetches that blocks both cloud metadata endpoints
/// and any non-public IP (loopback, RFC1918, CGNAT, link-local, ULA, documentation, etc.),
/// preventing DNS-rebinding TOCTOU pivots into internal services.
#[derive(Debug, Default)]
pub(super) struct PublicOnlyDnsResolver;

impl Resolve for PublicOnlyDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let clean = host
                .trim()
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim_end_matches('.')
                .to_ascii_lowercase();
            if is_blocked_metadata_hostname(&clean)
                || clean == "localhost"
                || clean.ends_with(".localhost")
                || clean.ends_with(".local")
                || clean.ends_with(".internal")
            {
                return Err(Box::new(SsrfBlockedError(
                    "Blocked public-origin DNS resolution targeting local or metadata host"
                        .to_string(),
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .collect();
            if addrs.is_empty() {
                return Err(Box::new(SsrfBlockedError(
                    "Hostname resolved to no addresses".to_string(),
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            for addr in &addrs {
                if is_non_public_ip(addr.ip()) {
                    return Err(Box::new(SsrfBlockedError(
                        "Resolved address is in a blocked private, loopback, or metadata range"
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

/// Returns `true` if `host` (hostname or bracketed/unbracketed IP string, ignoring trailing `.`)
/// matches a known cloud instance metadata endpoint hostname or literal IP.
pub fn is_blocked_metadata_hostname(raw_host: &str) -> bool {
    let host = raw_host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();

    matches!(
        host.as_str(),
        "169.254.169.254"
            | "169.254.170.2"
            | "100.100.100.200"
            | "192.0.0.192"
            | "metadata"
            | "metadata.google.internal"
            | "metadata.goog"
            | "metadata.azure.internal"
            | "metadata.nic.internal"
            | "metadata.packet.net"
            | "metadata.platformequinix.com"
            | "instance-data"
            | "instance-data.ec2.internal"
            | "metadata.tencentyun.com"
            | "fd00:ec2::254"
    )
}

fn reject_cloud_metadata_host_and_ip(parsed: &Url) -> Result<()> {
    let raw_host = parsed.host_str().context("URL is missing a host")?;
    if is_blocked_metadata_hostname(raw_host) {
        bail!("Requests to cloud metadata endpoints are blocked");
    }

    let host = raw_host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.');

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

/// Rejects URLs containing embedded `username:password@` credentials.
pub fn reject_url_credentials(url: &Url) -> Result<()> {
    if !url.username().is_empty() || url.password().is_some() {
        bail!("URL must not contain embedded credentials");
    }
    Ok(())
}

/// Returns `true` if `ip` is a private, loopback, CGNAT, link-local, ULA, unspecified,
/// multicast, or broadcast IP address (i.e. NOT globally routable public space).
fn is_non_public_ip(ip: IpAddr) -> bool {
    if is_blocked_metadata_ip(ip) {
        return true;
    }
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_documentation()
                || (o[0] == 100 && (64..=127).contains(&o[1])) // CGNAT 100.64.0.0/10
        }
        IpAddr::V6(v6) => {
            let seg = v6.segments();
            v6.is_loopback()
                || (seg[0] & 0xfe00) == 0xfc00 // ULA fc00::/7
                || (seg[0] == 0x2001 && seg[1] == 0x0db8) // documentation 2001:db8::/32
        }
    }
}

/// Returns `true` if `url` points at a public hostname or public literal IP (not RFC1918/loopback/local).
pub fn is_public_origin_url(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let clean = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if let Ok(ip) = clean.parse::<IpAddr>() {
        return !is_non_public_ip(ip);
    }
    !(clean == "localhost"
        || clean.ends_with(".localhost")
        || clean.ends_with(".local")
        || clean.ends_with(".internal"))
}

/// Enforces that a discovered back-channel URL (e.g. OIDC `token_endpoint`, `jwks_uri`, or
/// `userinfo_endpoint` advertised by a public issuer) targets a public host and resolves
/// exclusively to globally routable IP addresses.
pub async fn validate_public_backchannel_url(url: &Url) -> Result<()> {
    if !is_public_origin_url(url) {
        return Err(anyhow::Error::new(SsrfBlockedError(
            "Blocked public-to-private back-channel endpoint".to_string(),
        )));
    }
    let host = url
        .host_str()
        .ok_or_else(|| anyhow::anyhow!("Back-channel URL is missing a host"))?
        .trim_start_matches('[')
        .trim_end_matches(']');
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_non_public_ip(ip) {
            return Err(anyhow::Error::new(SsrfBlockedError(
                "Blocked back-channel endpoint targeting non-public IP".to_string(),
            )));
        }
        return Ok(());
    }
    let port = url.port_or_known_default().unwrap_or(443);
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|_| anyhow::anyhow!("Failed to resolve back-channel endpoint hostname"))?
        .collect();
    if addrs.is_empty() {
        bail!("Back-channel endpoint hostname resolved to no addresses");
    }
    for addr in &addrs {
        if is_non_public_ip(addr.ip()) {
            return Err(anyhow::Error::new(SsrfBlockedError(
                "Blocked back-channel endpoint resolving to non-public IP".to_string(),
            )));
        }
    }
    Ok(())
}

/// Validates an HTTP redirect target against SSRF, DNS-rebinding public-to-private pivots,
/// `https` -> `http` downgrades, control characters, and embedded credentials.
pub async fn validate_redirect_target(
    current: &Url,
    raw_location: &str,
    started_public: bool,
) -> Result<Url> {
    if raw_location.chars().any(|c| c.is_control()) {
        return Err(anyhow::Error::new(SsrfBlockedError(
            "Redirect Location header contains control characters".to_string(),
        )));
    }
    let next = current
        .join(raw_location.trim())
        .context("Invalid redirect Location URL")?;
    if !matches!(next.scheme(), "http" | "https") {
        return Err(anyhow::Error::new(SsrfBlockedError(format!(
            "Unsupported redirect URL scheme '{}'",
            next.scheme()
        ))));
    }
    if current.scheme() == "https" && next.scheme() != "https" {
        return Err(anyhow::Error::new(SsrfBlockedError(
            "Blocked HTTPS-to-HTTP redirect downgrade".to_string(),
        )));
    }
    reject_url_credentials(&next)
        .map_err(|e| anyhow::Error::new(SsrfBlockedError(e.to_string())))?;

    let checked = resolve_and_check_ssrf(next.as_str()).await?;
    if started_public {
        let host = checked
            .host_str()
            .context("Redirect URL is missing a host")?
            .trim_start_matches('[')
            .trim_end_matches(']')
            .trim_end_matches('.');
        if is_blocked_metadata_hostname(host) || !is_public_origin_url(&checked) {
            return Err(anyhow::Error::new(SsrfBlockedError(
                "Blocked redirect from public origin to private or local host".to_string(),
            )));
        }
        if let Ok(ip) = host.parse::<IpAddr>() {
            if is_non_public_ip(ip) {
                return Err(anyhow::Error::new(SsrfBlockedError(
                    "Blocked redirect from public origin to non-public IP".to_string(),
                )));
            }
        } else {
            let port = checked.port_or_known_default().unwrap_or(80);
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
                .await
                .map_err(|_| anyhow::anyhow!("Failed to resolve redirect hostname"))?
                .collect();
            if addrs.is_empty() {
                bail!("Redirect hostname resolved to no addresses");
            }
            for addr in &addrs {
                if is_non_public_ip(addr.ip()) {
                    return Err(anyhow::Error::new(SsrfBlockedError(
                        "Blocked redirect from public origin to hostname resolving to private/local IP"
                            .to_string(),
                    )));
                }
            }
        }
    }
    Ok(checked)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn validate_redirect_target_blocks_downgrade_credentials_controls_and_private_ips() {
        let public_https = Url::parse("https://api.example.com/v1/resource").unwrap();

        assert!(
            validate_redirect_target(&public_https, "http://cdn.example.com/file", true)
                .await
                .is_err(),
            "https -> http downgrade must be blocked"
        );
        assert!(
            validate_redirect_target(
                &public_https,
                "https://user:pass@cdn.example.com/file",
                true
            )
            .await
            .is_err(),
            "embedded credentials in redirect target must be blocked"
        );
        assert!(
            validate_redirect_target(
                &public_https,
                "https://cdn.example.com/file\r\nX-Injected: 1",
                true
            )
            .await
            .is_err(),
            "control characters in Location header must be blocked"
        );
        assert!(
            validate_redirect_target(&public_https, "https://127.0.0.1/internal", true)
                .await
                .is_err(),
            "redirect from public origin to loopback IP must be blocked"
        );
        assert!(
            validate_redirect_target(&public_https, "https://10.0.0.5/internal", true)
                .await
                .is_err(),
            "redirect from public origin to RFC1918 private IP must be blocked"
        );
        assert!(
            validate_redirect_target(&public_https, "https://100.64.0.1/internal", true)
                .await
                .is_err(),
            "redirect from public origin to CGNAT IP must be blocked"
        );
        assert!(
            validate_redirect_target(&public_https, "https://169.254.169.254/latest", false)
                .await
                .is_err(),
            "redirect to cloud metadata IP must always be blocked"
        );
        let ok = validate_redirect_target(&public_https, "https://8.8.8.8/ok", true)
            .await
            .unwrap();
        assert_eq!(ok.as_str(), "https://8.8.8.8/ok");
    }
}
