//! Per-request `RequestContext` extraction and hop-aligned forwarding header resolution.
//!
//! Owns `RequestContext` and `proxy_context_middleware`.
//! Does *not* own proxy config storage (`proxy`) or CSP/CIDR parsing (`proxy::validation`).
//! Invariants: ignores `X-Forwarded-*` and `CF-Connecting-IP` unless TCP peer IP is in
//! `trusted_proxies`; walks `X-Forwarded-For` and `X-Forwarded-Proto` right-to-left over raw
//! bytes so client-injected `obs-text` bytes cannot poison proxy-appended entries.

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::Ordering;

use axum::{
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, header},
    middleware::Next,
    response::Response,
};
use url::Url;

use super::{ProxyConfig, ProxyConfigHandle};

const MAX_USER_AGENT_LEN: usize = 512;

#[derive(Debug, Clone)]
pub struct RequestContext {
    pub peer_ip: Option<IpAddr>,
    pub client_ip: Option<IpAddr>,
    pub is_trusted_proxy: bool,
    pub effective_scheme: String,
    pub effective_host: Option<String>,
    pub request_origin: Option<String>,
    pub is_https: bool,
    pub user_agent: Option<String>,
}

impl RequestContext {
    pub fn client_ip_string(&self) -> Option<String> {
        self.client_ip.map(|ip| ip.to_string())
    }

    pub fn audit_context(&self) -> marquee_core::AuditContext {
        marquee_core::AuditContext::new(self.client_ip_string(), self.user_agent.clone())
    }

    pub fn effective_origin(&self) -> Option<String> {
        self.effective_host.as_ref().and_then(|host| {
            let candidate = format!("{}://{host}", self.effective_scheme);
            Url::parse(&candidate)
                .ok()
                .map(|u| u.origin().ascii_serialization())
                .filter(|o| o != "null")
        })
    }

    pub fn from_headers(config: &ProxyConfig, peer_ip: IpAddr, headers: &HeaderMap) -> Self {
        Self::from_headers_opt(config, Some(peer_ip), headers)
    }

    pub fn from_headers_opt(
        config: &ProxyConfig,
        peer_ip: Option<IpAddr>,
        headers: &HeaderMap,
    ) -> Self {
        let peer_ip = peer_ip.map(|ip| ip.to_canonical());
        let is_trusted_proxy = peer_ip.is_some_and(|ip| config.is_trusted_proxy(ip));

        let raw_host = last_header_str(headers, "host");
        let user_agent = last_header_str(headers, "user-agent").and_then(|ua| {
            let sanitized: String = ua
                .chars()
                .filter(|c| !c.is_control())
                .take(MAX_USER_AGENT_LEN)
                .collect();
            let trimmed = sanitized.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        });

        let (client_ip, trusted_hops) = match (peer_ip, is_trusted_proxy) {
            (Some(peer), true) => {
                let (ip, hops) = resolve_trusted_client_ip_and_hops(config, peer, headers);
                (Some(ip), hops)
            }
            (Some(peer), false) => (Some(peer), 0),
            (None, _) => (None, 0),
        };

        let effective_scheme = if is_trusted_proxy {
            resolve_trusted_scheme(headers, trusted_hops)
        } else {
            "http".to_string()
        };

        let has_forwarding_headers = headers.contains_key("x-forwarded-for")
            || headers.contains_key("x-forwarded-proto")
            || headers.contains_key("x-forwarded-host")
            || headers.contains_key("cf-connecting-ip")
            || headers.contains_key("forwarded");

        // Prefer configured PUBLIC_URL host only when a trusted proxy actually forwarded the
        // request (forwarding headers present). Direct LAN requests arriving via a Docker bridge
        // NAT gateway inside TRUSTED_PROXIES carry no forwarding headers and keep their real
        // `Host` header so direct same-origin LAN access works alongside PUBLIC_URL.
        // When forwarding headers are present, prefer PUBLIC_URL then `Host` over
        // `X-Forwarded-Host` so client-injected `X-Forwarded-Host` headers cannot spoof origins.
        let effective_host = if is_trusted_proxy && has_forwarding_headers {
            config
                .public_host()
                .or_else(|| raw_host.as_deref().and_then(sanitize_host))
                .or_else(|| {
                    last_header_comma_item(headers, "x-forwarded-host")
                        .as_deref()
                        .and_then(sanitize_host)
                })
        } else {
            raw_host.as_deref().and_then(sanitize_host)
        };

        let request_origin = extract_request_origin(headers);
        let is_https = effective_scheme == "https";

        Self {
            peer_ip,
            client_ip,
            is_trusted_proxy,
            effective_scheme,
            effective_host,
            request_origin,
            is_https,
            user_agent,
        }
    }
}

pub async fn proxy_context_middleware(
    State(proxy_handle): State<ProxyConfigHandle>,
    mut req: Request<axum::body::Body>,
    next: Next,
) -> Response {
    let proxy = proxy_handle.snapshot();
    let peer_ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip());

    if peer_ip.is_none()
        && !proxy.trusted_proxies.is_empty()
        && !proxy.warned_missing_connect_info.swap(true, Ordering::Relaxed)
    {
        tracing::warn!(
            "ConnectInfo<SocketAddr> missing on request while TRUSTED_PROXIES is configured; forwarding headers will not be trusted"
        );
    }

    let ctx = RequestContext::from_headers_opt(&proxy, peer_ip, req.headers());
    if let Some(ip) = ctx.client_ip {
        tracing::Span::current().record("client_ip", tracing::field::display(ip));
        req.extensions_mut().insert(marquee_arr_v3::ArrClientIp(ip));
    }
    req.extensions_mut().insert(ctx);
    next.run(req).await
}

fn resolve_trusted_client_ip_and_hops(
    config: &ProxyConfig,
    peer_ip: IpAddr,
    headers: &HeaderMap,
) -> (IpAddr, usize) {
    const MAX_XFF_HOPS: usize = 64;

    let mut xff_trusted_hops: usize = 0;
    let mut xff_client_ip: Option<IpAddr> = None;
    let mut last_trusted: Option<IpAddr> = None;
    let mut walked: usize = 0;

    'outer: for val in headers.get_all("x-forwarded-for").iter().rev() {
        for raw_entry in val.as_bytes().rsplit(|&b| b == b',') {
            let trimmed = raw_entry.trim_ascii();
            if trimmed.is_empty() {
                continue;
            }
            if walked >= MAX_XFF_HOPS {
                break 'outer;
            }
            walked += 1;
            let Some(parsed) = std::str::from_utf8(trimmed)
                .ok()
                .and_then(|s| s.parse::<IpAddr>().ok())
            else {
                xff_client_ip = Some(last_trusted.unwrap_or(peer_ip));
                break 'outer;
            };
            let canonical = parsed.to_canonical();
            if !config.is_trusted_proxy(canonical) {
                xff_client_ip = Some(canonical);
                break 'outer;
            }
            xff_trusted_hops += 1;
            last_trusted = Some(canonical);
        }
    }
    if xff_client_ip.is_none() {
        xff_client_ip = last_trusted;
    }

    let total_trusted_hops = 1usize.saturating_add(xff_trusted_hops);

    if config.trust_cf_connecting_ip
        && let Some(raw_cf) = last_header_str(headers, "cf-connecting-ip")
        && let Ok(ip) = raw_cf.parse::<IpAddr>()
    {
        return (ip.to_canonical(), total_trusted_hops);
    }

    (xff_client_ip.unwrap_or(peer_ip), total_trusted_hops)
}

fn resolve_trusted_scheme(headers: &HeaderMap, trusted_hops: usize) -> String {
    let target = trusted_hops.max(1);
    let chosen = headers
        .get_all("x-forwarded-proto")
        .iter()
        .rev()
        .flat_map(|v| v.as_bytes().rsplit(|&b| b == b','))
        .map(<[u8]>::trim_ascii)
        .filter(|s| !s.is_empty())
        .take(target)
        .last();
    match chosen {
        Some(bytes) if bytes.eq_ignore_ascii_case(b"https") => "https".to_string(),
        _ => "http".to_string(),
    }
}

fn extract_request_origin(headers: &HeaderMap) -> Option<String> {
    let origin_headers: Vec<_> = headers.get_all(header::ORIGIN).iter().collect();
    if !origin_headers.is_empty() {
        if origin_headers.len() > 1 {
            return None;
        }
        let raw = origin_headers[0].to_str().ok()?.trim();
        let parsed = Url::parse(raw).ok()?;
        if !matches!(parsed.scheme(), "http" | "https")
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || (parsed.path() != "/" && !parsed.path().is_empty())
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return None;
        }
        let origin = parsed.origin().ascii_serialization();
        return (origin != "null").then_some(origin);
    }

    let referer_headers: Vec<_> = headers.get_all(header::REFERER).iter().collect();
    if referer_headers.len() != 1 {
        return None;
    }
    let raw = referer_headers[0].to_str().ok()?.trim();
    let parsed = Url::parse(raw).ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return None;
    }
    let origin = parsed.origin().ascii_serialization();
    (origin != "null").then_some(origin)
}

fn sanitize_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 255
        || trimmed.chars().any(|c| {
            !c.is_ascii()
                || c.is_ascii_control()
                || c.is_ascii_whitespace()
                || matches!(c, '/' | '\\' | '@' | '?' | '#')
        })
    {
        return None;
    }
    let parsed = Url::parse(&format!("http://{trimmed}")).ok()?;
    if parsed.host_str().is_none()
        || parsed.path() != "/"
        || !parsed.username().is_empty()
        || parsed.port() == Some(0)
    {
        return None;
    }
    Some(trimmed.to_string())
}

fn last_header_str(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(name)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .map(str::trim)
        .rfind(|s| !s.is_empty())
        .map(str::to_string)
}

fn last_header_comma_item(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(name)
        .iter()
        .rev()
        .flat_map(|v| v.as_bytes().rsplit(|&b| b == b','))
        .map(<[u8]>::trim_ascii)
        .find(|s| !s.is_empty())
        .and_then(|b| std::str::from_utf8(b).ok())
        .map(str::to_string)
}
