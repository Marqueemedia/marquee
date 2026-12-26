//! Strict validation and canonicalization for `public_url`, `trusted_proxies`, and CSP3
//! `frame-ancestors`.
//!
//! Owns `parse_public_url_strict`, `parse_trusted_proxies_strict`, `validate_frame_ancestors`,
//! and `canonicalize_ip_net`.
//! Does *not* own live config storage (`proxy`) or header parsing (`proxy::context`).
//! Invariants: truncates CIDR host bits via `IpNet::trunc()` and maps IPv4-mapped IPv6 CIDRs;
//! restricts `frame-ancestors` strictly to `'none'`, `'self'`, or explicit
//! `http(s)://[*.]<non-wildcard-host>[:port]` tokens.

use std::net::IpAddr;

use ipnet::IpNet;
use url::Url;

use super::MAX_TRUSTED_PROXIES;

pub(super) fn sanitize_frame_ancestors(raw: &str) -> String {
    match validate_frame_ancestors(raw) {
        Ok(valid) => valid,
        Err(reason) => {
            tracing::warn!(
                reason = %reason,
                "Invalid FRAME_ANCESTORS value ignored; defaulting to 'self'"
            );
            "'self'".to_string()
        }
    }
}

fn normalize_base_path(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "/" {
        String::new()
    } else if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    }
}

/// Validates and parses an optional public URL into `(public_origin, base_path, public_is_https)`.
pub fn parse_public_url_strict(raw: &str) -> Result<(Option<String>, String, bool), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok((None, String::new(), false));
    }
    let parsed = Url::parse(trimmed).map_err(|e| format!("Invalid public_url '{trimmed}': {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("public_url must use http:// or https://".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("public_url must not contain embedded credentials".to_string());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("public_url must not contain a query string or fragment".to_string());
    }
    let origin = parsed.origin().ascii_serialization();
    if origin == "null" {
        return Err("public_url must have a valid host".to_string());
    }
    let public_is_https = parsed.scheme() == "https";
    let base_path = normalize_base_path(parsed.path());
    Ok((Some(origin), base_path, public_is_https))
}

/// Validates and parses a list of IP addresses or CIDR ranges for `trusted_proxies`.
pub fn parse_trusted_proxies_strict(entries: &[String]) -> Result<Vec<IpNet>, String> {
    let mut nets = Vec::with_capacity(entries.len().min(MAX_TRUSTED_PROXIES));
    for raw in entries {
        let t = raw.trim();
        if t.is_empty() {
            continue;
        }
        if nets.len() >= MAX_TRUSTED_PROXIES {
            return Err(format!(
                "trusted_proxies cannot exceed {MAX_TRUSTED_PROXIES} entries"
            ));
        }
        let net = if let Ok(parsed_net) = t.parse::<IpNet>() {
            canonicalize_ip_net(parsed_net)
        } else if let Ok(ip) = t.parse::<IpAddr>() {
            IpNet::from(ip.to_canonical())
        } else {
            return Err(format!(
                "Invalid trusted proxy entry '{t}': expected an IP address or CIDR range"
            ));
        };
        if net.prefix_len() == 0 {
            return Err(format!(
                "Wildcard CIDR '{t}' (/0) is not permitted in trusted_proxies"
            ));
        }
        if !nets.contains(&net) {
            nets.push(net);
        }
    }
    Ok(nets)
}

fn is_valid_port_str(port: &str) -> bool {
    !port.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|p| p > 0)
}

fn is_valid_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || host.contains('*') {
        return false;
    }
    if host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn is_valid_frame_ancestor_source(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    let authority = if let Some(rest) = lower.strip_prefix("https://") {
        rest
    } else if let Some(rest) = lower.strip_prefix("http://") {
        rest
    } else {
        return false;
    };
    if authority.is_empty()
        || authority
            .bytes()
            .any(|b| matches!(b, b'/' | b'?' | b'#' | b'@'))
    {
        return false;
    }

    if let Some(rest) = authority.strip_prefix('[') {
        let Some(end_bracket) = rest.find(']') else {
            return false;
        };
        let ipv6_str = &rest[..end_bracket];
        if ipv6_str.parse::<std::net::Ipv6Addr>().is_err() {
            return false;
        }
        let after = &rest[end_bracket + 1..];
        return after.is_empty() || after.strip_prefix(':').is_some_and(is_valid_port_str);
    }

    let (host, port_opt) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if let Some(port) = port_opt
        && !is_valid_port_str(port)
    {
        return false;
    }

    if let Some(wildcard_base) = host.strip_prefix("*.") {
        // Disallow bare `*.`, nested wildcards, or wildcard IP literals.
        return wildcard_base.parse::<std::net::Ipv4Addr>().is_err()
            && is_valid_hostname(wildcard_base);
    }

    host.parse::<std::net::Ipv4Addr>().is_ok() || is_valid_hostname(host)
}

/// Strictly validates a CSP3 `frame-ancestors` directive value.
///
/// Permits only `'none'` (alone), `'self'`, or explicit `http(s)://[*.]<non-wildcard-host>[:port]`
/// sources, rejecting bare schemes (`http:`, `https:`), wildcards (`*`, `http://*`, `*:*`),
/// paths/queries/fragments, embedded credentials, and invalid quoted keywords.
pub fn validate_frame_ancestors(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let value = if trimmed.is_empty() {
        "'self'"
    } else {
        trimmed
    };
    if value.len() > 512 {
        return Err("frame_ancestors must be at most 512 characters".to_string());
    }
    if value
        .chars()
        .any(|c| !c.is_ascii() || c.is_ascii_control() || matches!(c, ';' | ',' | '"' | '\\'))
    {
        return Err("frame_ancestors contains invalid CSP characters".to_string());
    }
    let tokens: Vec<&str> = value.split_whitespace().collect();
    if tokens.is_empty() {
        return Err("frame_ancestors must not be empty".to_string());
    }
    if tokens.len() > 1 && tokens.iter().any(|t| t.eq_ignore_ascii_case("'none'")) {
        return Err("frame_ancestors cannot combine 'none' with other sources".to_string());
    }
    for token in &tokens {
        let lower = token.to_ascii_lowercase();
        if lower == "'none'" || lower == "'self'" {
            continue;
        }
        if token.starts_with('\'') || token.ends_with('\'') {
            return Err(format!("Invalid CSP keyword in frame_ancestors: {token}"));
        }
        if lower == "*" {
            return Err(
                "Wildcard '*' is not permitted in frame_ancestors (disables clickjacking protection)"
                    .to_string(),
            );
        }
        if !is_valid_frame_ancestor_source(token) {
            return Err(format!(
                "Invalid frame_ancestors source '{token}': expected 'none', 'self', or http(s)://[*.]host[:port]"
            ));
        }
    }
    Ok(tokens.join(" "))
}

pub(super) fn parse_trusted_proxies<I, S>(entries: I) -> Vec<IpNet>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut nets = Vec::new();
    for part in entries {
        let t = part.as_ref().trim();
        if t.is_empty() {
            continue;
        }
        if nets.len() >= MAX_TRUSTED_PROXIES {
            tracing::warn!(
                limit = MAX_TRUSTED_PROXIES,
                "Truncating trusted_proxies entries exceeding maximum limit"
            );
            break;
        }
        let parsed = if let Ok(net) = t.parse::<IpNet>() {
            Some(canonicalize_ip_net(net))
        } else if let Ok(ip) = t.parse::<IpAddr>() {
            Some(IpNet::from(ip.to_canonical()))
        } else {
            tracing::warn!(entry = t, "Ignoring invalid trusted proxy entry");
            None
        };
        if let Some(net) = parsed {
            if net.prefix_len() == 0 {
                tracing::warn!(entry = t, "Ignoring wildcard /0 trusted proxy entry");
                continue;
            }
            if !nets.contains(&net) {
                nets.push(net);
            }
        }
    }
    nets
}

pub(super) fn parse_public_url(raw: &str) -> (Option<String>, String, bool) {
    match parse_public_url_strict(raw) {
        Ok(parsed) => parsed,
        Err(err) => {
            tracing::warn!(error = %err, "Ignoring invalid PUBLIC_URL value");
            (None, String::new(), false)
        }
    }
}

pub(super) fn canonicalize_ip_net(net: IpNet) -> IpNet {
    let truncated = net.trunc();
    match truncated {
        IpNet::V6(v6) => {
            if let Some(ipv4) = v6.addr().to_ipv4_mapped()
                && v6.prefix_len() >= 96
            {
                let v4_prefix = v6.prefix_len() - 96;
                if let Ok(v4_net) = ipnet::Ipv4Net::new(ipv4, v4_prefix) {
                    return IpNet::V4(v4_net.trunc());
                }
            }
            IpNet::V6(v6)
        }
        other => other,
    }
}
