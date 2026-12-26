//! Reverse-proxy validation adapter delegating to canonical `marquee_core::settings` validators.
//!
//! Re-exports `parse_public_url_strict`, `parse_trusted_proxies_strict`,
//! `validate_frame_ancestors`, and `canonicalize_ip_net`, and provides lenient env-parsing
//! wrappers (`parse_public_url`, `parse_trusted_proxies`, `sanitize_frame_ancestors`) for startup.
//! Does *not* own live config storage (`proxy`) or header parsing (`proxy::context`).

use std::net::IpAddr;

use ipnet::IpNet;

use super::MAX_TRUSTED_PROXIES;

pub use marquee_core::settings::{
    parse_public_url_strict, parse_trusted_proxies_strict, validate_frame_ancestors,
};
pub(super) use marquee_core::settings::canonicalize_ip_net;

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
