//! Reverse-proxy trust resolution, `RequestContext` extraction, and CSP/framing configuration.
//!
//! Owns `ProxyConfig`, live-reloadable `ProxyConfigHandle`, strict validation for `public_url`,
//! `trusted_proxies`, and `frame_ancestors`, and `proxy_context_middleware`.
//! Invariants: `X-Forwarded-*` and `CF-Connecting-IP` headers are honored only when the TCP peer IP
//! matches a trusted proxy CIDR; hop counts are walked right-to-left to prevent header spoofing.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, RwLock};
use std::sync::atomic::{AtomicBool, Ordering};

use axum::{
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, HeaderValue},
    middleware::Next,
    response::Response,
};
use ipnet::IpNet;
use marquee_core::GeneralSettings;
use url::Url;

const MAX_USER_AGENT_LEN: usize = 512;
const MAX_TRUSTED_PROXIES: usize = 64;

#[derive(Debug, Clone)]
pub struct ProxyConfig {
    pub trusted_proxies: Vec<IpNet>,
    pub public_origin: Option<String>,
    pub base_path: String,
    /// Subpath mounted into the Axum router at process startup. Changing `base_path` at
    /// runtime updates URLs and `<base href>` immediately, but re-nesting the router
    /// requires a process restart.
    pub mounted_base_path: String,
    pub frame_ancestors: String,
    pub csp_header: HeaderValue,
    pub frame_options_header: Option<HeaderValue>,
    pub trust_cf_connecting_ip: bool,
    env_trusted_proxies: Vec<IpNet>,
    env_public_origin: Option<String>,
    env_base_path: String,
    env_public_is_https: bool,
    env_frame_ancestors: Option<String>,
    warned_missing_connect_info: Arc<AtomicBool>,
}

/// Live-reloadable handle to the active `ProxyConfig`.
///
/// Always clone the `Arc<ProxyConfig>` snapshot before any `.await` so the read lock is
/// held only for a few nanoseconds.
#[derive(Debug, Clone)]
pub struct ProxyConfigHandle(Arc<RwLock<Arc<ProxyConfig>>>);

impl ProxyConfigHandle {
    pub fn new(mut cfg: ProxyConfig) -> Self {
        if cfg.mounted_base_path.is_empty() && !cfg.base_path.is_empty() {
            cfg.mounted_base_path = cfg.base_path.clone();
        }
        Self(Arc::new(RwLock::new(Arc::new(cfg))))
    }

    pub fn snapshot(&self) -> Arc<ProxyConfig> {
        self.0
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn replace(&self, cfg: ProxyConfig) {
        let mut guard = self.0.write().unwrap_or_else(|e| e.into_inner());
        *guard = Arc::new(cfg);
    }

    pub fn reload_from_general(&self, general: &GeneralSettings) -> Arc<ProxyConfig> {
        let mut guard = self.0.write().unwrap_or_else(|e| e.into_inner());
        let next = Arc::new(guard.apply_general(general));
        *guard = next.clone();
        next
    }
}

impl Default for ProxyConfig {
    fn default() -> Self {
        let frame_ancestors = "'self'".to_string();
        let (csp_header, frame_options_header) = build_csp_headers(&frame_ancestors);
        Self {
            trusted_proxies: Vec::new(),
            public_origin: None,
            base_path: String::new(),
            mounted_base_path: String::new(),
            frame_ancestors,
            csp_header,
            frame_options_header,
            trust_cf_connecting_ip: false,
            env_trusted_proxies: Vec::new(),
            env_public_origin: None,
            env_base_path: String::new(),
            env_public_is_https: false,
            env_frame_ancestors: None,
            warned_missing_connect_info: Arc::new(AtomicBool::new(false)),
        }
    }
}

fn build_csp_headers(frame_ancestors: &str) -> (HeaderValue, Option<HeaderValue>) {
    let csp = format!(
        "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; img-src 'self' data: https:; connect-src 'self'; manifest-src 'self'; object-src 'none'; frame-ancestors {frame_ancestors}; base-uri 'self'; form-action 'self'"
    );
    let csp_header = HeaderValue::from_str(&csp).unwrap_or_else(|_| {
        HeaderValue::from_static(
            "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; img-src 'self' data: https:; connect-src 'self'; manifest-src 'self'; object-src 'none'; frame-ancestors 'self'; base-uri 'self'; form-action 'self'",
        )
    });
    let frame_options_header = match frame_ancestors.trim() {
        "'none'" => Some(HeaderValue::from_static("DENY")),
        "'self'" => Some(HeaderValue::from_static("SAMEORIGIN")),
        _ => None,
    };
    (csp_header, frame_options_header)
}

fn sanitize_frame_ancestors(raw: &str) -> String {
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

/// Validates a CSP `frame-ancestors` directive value against header/directive injection
/// and unsafe wildcard/scheme values.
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
        if lower == "*" {
            return Err(
                "Wildcard '*' is not permitted in frame_ancestors (disables clickjacking protection)"
                    .to_string(),
            );
        }
        if lower.starts_with("javascript:")
            || lower.starts_with("data:")
            || lower.starts_with("blob:")
            || lower.starts_with("vbscript:")
            || lower.starts_with("filesystem:")
        {
            return Err(format!("Unsafe scheme in frame_ancestors: {token}"));
        }
    }
    Ok(value.to_string())
}

fn parse_trusted_proxies<I, S>(entries: I) -> Vec<IpNet>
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

fn parse_public_url(raw: &str) -> (Option<String>, String, bool) {
    match parse_public_url_strict(raw) {
        Ok(parsed) => parsed,
        Err(err) => {
            tracing::warn!(error = %err, "Ignoring invalid PUBLIC_URL value");
            (None, String::new(), false)
        }
    }
}

impl ProxyConfig {
    pub fn from_env() -> Self {
        Self::from_env_and_general(None)
    }

    /// Builds startup `ProxyConfig` from environment variables merged with persisted
    /// `GeneralSettings` (DB values take precedence when explicitly configured, while
    /// empty/default persisted fields preserve non-empty environment defaults).
    pub fn from_env_and_general(general: Option<&GeneralSettings>) -> Self {
        let env_trusted_raw = std::env::var("TRUSTED_PROXIES").ok();
        let env_public_raw = std::env::var("PUBLIC_URL").ok();
        let env_frame_raw = std::env::var("FRAME_ANCESTORS").ok();
        let trust_cf_connecting_ip = std::env::var("TRUST_CF_CONNECTING_IP")
            .ok()
            .is_some_and(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes"
                )
            });

        Self::from_env_values_and_general(
            env_public_raw.as_deref(),
            env_trusted_raw.as_deref(),
            env_frame_raw.as_deref(),
            trust_cf_connecting_ip,
            general,
        )
    }

    /// Deterministic builder taking explicit env var values (used by `from_env_and_general`
    /// and unit/integration tests without mutating process-global environment variables).
    pub fn from_env_values_and_general(
        env_public_url: Option<&str>,
        env_trusted_proxies_raw: Option<&str>,
        env_frame_ancestors_raw: Option<&str>,
        trust_cf_connecting_ip: bool,
        general: Option<&GeneralSettings>,
    ) -> Self {
        let env_trusted_proxies: Vec<IpNet> = env_trusted_proxies_raw
            .map(|raw| parse_trusted_proxies(raw.split(',')))
            .unwrap_or_default();

        let (env_public_origin, env_base_path, env_public_is_https) = env_public_url
            .map(parse_public_url)
            .unwrap_or((None, String::new(), false));

        let env_frame_ancestors = env_frame_ancestors_raw
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(sanitize_frame_ancestors);

        let effective_env_fa = env_frame_ancestors
            .clone()
            .unwrap_or_else(|| "'self'".to_string());

        let (trusted_proxies, public_origin, base_path, public_is_https, frame_ancestors) =
            if let Some(g) = general {
                let trusted = if g.trusted_proxies.iter().all(|s| s.trim().is_empty()) {
                    env_trusted_proxies.clone()
                } else {
                    match parse_trusted_proxies_strict(&g.trusted_proxies) {
                        Ok(v) if !v.is_empty() => v,
                        Ok(_) => env_trusted_proxies.clone(),
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "Ignoring invalid persisted trusted_proxies on startup; keeping env defaults"
                            );
                            env_trusted_proxies.clone()
                        }
                    }
                };
                let (origin, bp, is_https) = if g.public_url.trim().is_empty() {
                    (
                        env_public_origin.clone(),
                        env_base_path.clone(),
                        env_public_is_https,
                    )
                } else {
                    match parse_public_url_strict(&g.public_url) {
                        Ok(v) => v,
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "Ignoring invalid persisted public_url on startup; keeping env defaults"
                            );
                            (
                                env_public_origin.clone(),
                                env_base_path.clone(),
                                env_public_is_https,
                            )
                        }
                    }
                };
                let g_fa_trimmed = g.frame_ancestors.trim();
                let fa = if g_fa_trimmed.is_empty() || g_fa_trimmed == "'self'" {
                    effective_env_fa
                } else {
                    match validate_frame_ancestors(g_fa_trimmed) {
                        Ok(v) => v,
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "Ignoring invalid persisted frame_ancestors on startup; keeping env defaults"
                            );
                            effective_env_fa
                        }
                    }
                };
                (trusted, origin, bp, is_https, fa)
            } else {
                (
                    env_trusted_proxies.clone(),
                    env_public_origin.clone(),
                    env_base_path.clone(),
                    env_public_is_https,
                    effective_env_fa,
                )
            };

        if public_is_https && trusted_proxies.is_empty() {
            tracing::warn!(
                "PUBLIC_URL is https:// but TRUSTED_PROXIES is empty; proxy X-Forwarded-Proto headers will be ignored and session cookies may omit Secure"
            );
        }

        let (csp_header, frame_options_header) = build_csp_headers(&frame_ancestors);

        Self {
            trusted_proxies,
            public_origin,
            mounted_base_path: base_path.clone(),
            base_path,
            frame_ancestors,
            csp_header,
            frame_options_header,
            trust_cf_connecting_ip,
            env_trusted_proxies,
            env_public_origin,
            env_base_path,
            env_public_is_https,
            env_frame_ancestors,
            warned_missing_connect_info: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Produces a live-reloaded `ProxyConfig` from updated `GeneralSettings`,
    /// preserving the startup `mounted_base_path`, `trust_cf_connecting_ip`, and any
    /// non-empty environment defaults when the corresponding persisted field is empty/default.
    pub fn apply_general(&self, general: &GeneralSettings) -> Self {
        let parsed_trusted = parse_trusted_proxies(&general.trusted_proxies);
        let trusted_proxies = if parsed_trusted.is_empty() {
            self.env_trusted_proxies.clone()
        } else {
            parsed_trusted
        };
        let (public_origin, base_path, public_is_https) = if general.public_url.trim().is_empty() {
            (
                self.env_public_origin.clone(),
                self.env_base_path.clone(),
                self.env_public_is_https,
            )
        } else {
            parse_public_url(&general.public_url)
        };
        let g_fa = general.frame_ancestors.trim();
        let frame_ancestors = if g_fa.is_empty() || g_fa == "'self'" {
            self.env_frame_ancestors
                .clone()
                .unwrap_or_else(|| "'self'".to_string())
        } else {
            sanitize_frame_ancestors(g_fa)
        };
        if public_is_https && trusted_proxies.is_empty() {
            tracing::warn!(
                "PUBLIC_URL is https:// but trusted_proxies is empty; proxy X-Forwarded-Proto headers will be ignored and session cookies may omit Secure"
            );
        }
        let (csp_header, frame_options_header) = build_csp_headers(&frame_ancestors);
        Self {
            trusted_proxies,
            public_origin,
            base_path,
            mounted_base_path: self.mounted_base_path.clone(),
            frame_ancestors,
            csp_header,
            frame_options_header,
            trust_cf_connecting_ip: self.trust_cf_connecting_ip,
            env_trusted_proxies: self.env_trusted_proxies.clone(),
            env_public_origin: self.env_public_origin.clone(),
            env_base_path: self.env_base_path.clone(),
            env_public_is_https: self.env_public_is_https,
            env_frame_ancestors: self.env_frame_ancestors.clone(),
            warned_missing_connect_info: self.warned_missing_connect_info.clone(),
        }
    }

    pub fn env_trusted_proxies_strings(&self) -> Vec<String> {
        self.env_trusted_proxies
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    pub fn env_public_url_string(&self) -> Option<String> {
        self.env_public_origin
            .as_deref()
            .map(|origin| format!("{}{}", origin.trim_end_matches('/'), self.env_base_path))
    }

    pub fn env_frame_ancestors(&self) -> Option<&str> {
        self.env_frame_ancestors.as_deref()
    }

    pub fn public_host(&self) -> Option<String> {
        let origin = self.public_origin.as_deref()?;
        let parsed = Url::parse(origin).ok()?;
        let host = parsed.host_str()?;
        match parsed.port() {
            Some(port) => Some(format!("{host}:{port}")),
            None => Some(host.to_string()),
        }
    }

    pub fn is_trusted_proxy(&self, ip: IpAddr) -> bool {
        let canonical = ip.to_canonical();
        self.trusted_proxies
            .iter()
            .any(|net| net.contains(&canonical))
    }

    pub fn public_url_string(&self) -> Option<String> {
        self.public_origin
            .as_deref()
            .map(|origin| format!("{}{}", origin.trim_end_matches('/'), self.base_path))
    }

    pub fn cookie_path(&self) -> &str {
        if self.mounted_base_path.is_empty() {
            "/"
        } else {
            &self.mounted_base_path
        }
    }
}

#[derive(Debug, Clone)]
pub struct RequestContext {
    pub peer_ip: Option<IpAddr>,
    pub client_ip: Option<IpAddr>,
    pub is_trusted_proxy: bool,
    pub effective_scheme: String,
    pub effective_host: Option<String>,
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

        let is_https = effective_scheme == "https";

        Self {
            peer_ip,
            client_ip,
            is_trusted_proxy,
            effective_scheme,
            effective_host,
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

    // Walk right-to-left over raw bytes so attacker-injected `obs-text` bytes on the left
    // cannot discard valid proxy-appended rightmost IPs, while still stopping immediately
    // on the first non-UTF-8 or malformed entry encountered from the right.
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

    // Total trusted proxy hops: the immediate TCP peer (1) + any trailing trusted proxies in XFF.
    let total_trusted_hops = 1usize.saturating_add(xff_trusted_hops);

    // SECURITY NOTE: When `TRUST_CF_CONNECTING_IP=true`, any peer in `TRUSTED_PROXIES`
    // is trusted to supply `CF-Connecting-IP` ahead of `X-Forwarded-For`. Operators
    // running a mixed-traffic local reverse proxy (Cloudflare + direct LAN) must strip
    // `CF-Connecting-IP` on non-Cloudflare listeners to prevent client IP spoofing.
    if config.trust_cf_connecting_ip
        && let Some(raw_cf) = last_header_str(headers, "cf-connecting-ip")
        && let Ok(ip) = raw_cf.parse::<IpAddr>()
    {
        return (ip.to_canonical(), total_trusted_hops);
    }

    (xff_client_ip.unwrap_or(peer_ip), total_trusted_hops)
}

/// Resolves the client-facing scheme from `X-Forwarded-Proto`, aligned with the number of
/// trusted proxy hops walked in `X-Forwarded-For`.
///
/// - For a 1-hop trusted proxy where a client spoofed `https` over plain HTTP (`https, http`),
///   selects the rightmost 1st entry (`http`) so spoofing fails.
/// - For a 2-hop trusted proxy chain (e.g. TLS-terminating CDN/ALB -> internal trusted HTTP
///   proxy -> Marquee producing `https, http`), walks 2 hops from the right and selects `https`.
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

fn canonicalize_ip_net(net: IpNet) -> IpNet {
    match net {
        IpNet::V6(v6) => {
            if let Some(ipv4) = v6.addr().to_ipv4_mapped()
                && v6.prefix_len() >= 96
            {
                let v4_prefix = v6.prefix_len() - 96;
                if let Ok(v4_net) = ipnet::Ipv4Net::new(ipv4, v4_prefix) {
                    return IpNet::V4(v4_net);
                }
            }
            IpNet::V6(v6)
        }
        other => other,
    }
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
    if parsed.host_str().is_none() || parsed.path() != "/" || !parsed.username().is_empty() {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn cloudflare_connecting_ip_takes_precedence_over_xff_when_enabled() {
        let cfg = ProxyConfig {
            trusted_proxies: vec![canonicalize_ip_net("::ffff:127.0.0.1/128".parse().unwrap())],
            trust_cf_connecting_ip: true,
            ..Default::default()
        };

        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "172.68.10.5".parse().unwrap());
        headers.insert("cf-connecting-ip", "203.0.113.77".parse().unwrap());

        let ctx = RequestContext::from_headers(&cfg, IpAddr::V4(Ipv4Addr::LOCALHOST), &headers);
        assert!(ctx.is_trusted_proxy);
        assert_eq!(
            ctx.client_ip,
            Some("203.0.113.77".parse::<IpAddr>().unwrap())
        );

        // Ignored when peer is untrusted even if header is present.
        let untrusted = RequestContext::from_headers(
            &cfg,
            IpAddr::V4(Ipv4Addr::new(198, 51, 100, 99)),
            &headers,
        );
        assert!(!untrusted.is_trusted_proxy);
        assert_eq!(
            untrusted.client_ip,
            Some(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 99)))
        );
    }

    #[test]
    fn all_proxy_connection_presets_resolve_origin_https_and_client_ip() {
        use std::net::Ipv6Addr;

        // 1. Direct (LAN / Localhost, No Proxy): spoofed X-Forwarded-* headers must be ignored.
        let direct = ProxyConfig::default();
        let mut spoofed = HeaderMap::new();
        spoofed.insert("host", "192.168.1.50:9898".parse().unwrap());
        spoofed.insert("x-forwarded-proto", "https".parse().unwrap());
        spoofed.insert("x-forwarded-host", "evil.example.com".parse().unwrap());
        spoofed.insert("x-forwarded-for", "1.2.3.4".parse().unwrap());
        let ctx_direct = RequestContext::from_headers(
            &direct,
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)),
            &spoofed,
        );
        assert!(!ctx_direct.is_trusted_proxy);
        assert!(!ctx_direct.is_https);
        assert_eq!(
            ctx_direct.effective_origin().as_deref(),
            Some("http://192.168.1.50:9898")
        );
        assert_eq!(
            ctx_direct.client_ip,
            Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)))
        );

        // 2. Nginx / NPM & Pangolin (Docker/LAN bridge): trusts X-Forwarded-Proto/Host/For.
        let npm_cfg = ProxyConfig::default().apply_general(&GeneralSettings {
            public_url: "https://marquee.example.com".to_string(),
            trusted_proxies: vec![
                "127.0.0.1/32".into(),
                "::1/128".into(),
                "172.16.0.0/12".into(),
                "10.0.0.0/8".into(),
                "192.168.0.0/16".into(),
            ],
            ..Default::default()
        });
        let mut npm_headers = HeaderMap::new();
        npm_headers.insert("host", "marquee:9898".parse().unwrap());
        npm_headers.insert("x-forwarded-proto", "https".parse().unwrap());
        npm_headers.insert("x-forwarded-host", "marquee.example.com".parse().unwrap());
        npm_headers.insert("x-forwarded-for", "203.0.113.42, 172.18.0.2".parse().unwrap());
        let ctx_npm = RequestContext::from_headers(
            &npm_cfg,
            IpAddr::V4(Ipv4Addr::new(172, 18, 0, 2)),
            &npm_headers,
        );
        assert!(ctx_npm.is_trusted_proxy);
        assert!(ctx_npm.is_https);
        assert_eq!(
            ctx_npm.effective_origin().as_deref(),
            Some("https://marquee.example.com")
        );
        assert_eq!(
            ctx_npm.client_ip,
            Some("203.0.113.42".parse::<IpAddr>().unwrap())
        );

        // 3. Caddy over IPv6 loopback (::1) with Host preserved and X-Forwarded-Proto: https.
        let caddy_cfg = ProxyConfig::default().apply_general(&GeneralSettings {
            public_url: "https://media.home.arpa".to_string(),
            trusted_proxies: vec!["127.0.0.1/32".into(), "::1/128".into(), "172.16.0.0/12".into()],
            ..Default::default()
        });
        let mut caddy_headers = HeaderMap::new();
        caddy_headers.insert("host", "media.home.arpa".parse().unwrap());
        caddy_headers.insert("x-forwarded-proto", "https".parse().unwrap());
        caddy_headers.insert("x-forwarded-for", "198.51.100.12".parse().unwrap());
        let ctx_caddy = RequestContext::from_headers(
            &caddy_cfg,
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            &caddy_headers,
        );
        assert!(ctx_caddy.is_trusted_proxy);
        assert!(ctx_caddy.is_https);
        assert_eq!(
            ctx_caddy.effective_origin().as_deref(),
            Some("https://media.home.arpa")
        );
        assert_eq!(
            ctx_caddy.client_ip,
            Some("198.51.100.12".parse::<IpAddr>().unwrap())
        );

        // 4. Traefik in Kubernetes/Docker (10.0.0.0/8) with subpath /marquee.
        let traefik_cfg = ProxyConfig::default().apply_general(&GeneralSettings {
            public_url: "https://apps.example.com/marquee".to_string(),
            trusted_proxies: vec![
                "127.0.0.1/32".into(),
                "::1/128".into(),
                "172.16.0.0/12".into(),
                "10.0.0.0/8".into(),
            ],
            ..Default::default()
        });
        assert_eq!(traefik_cfg.base_path, "/marquee");
        assert_eq!(traefik_cfg.mounted_base_path, "");
        assert_eq!(traefik_cfg.cookie_path(), "/");
        let traefik_startup_cfg = ProxyConfig::from_env_and_general(Some(&GeneralSettings {
            public_url: "https://apps.example.com/marquee".to_string(),
            trusted_proxies: vec![
                "127.0.0.1/32".into(),
                "::1/128".into(),
                "172.16.0.0/12".into(),
                "10.0.0.0/8".into(),
            ],
            ..Default::default()
        }));
        assert_eq!(traefik_startup_cfg.mounted_base_path, "/marquee");
        assert_eq!(traefik_startup_cfg.cookie_path(), "/marquee");
        let mut traefik_headers = HeaderMap::new();
        traefik_headers.insert("host", "apps.example.com".parse().unwrap());
        traefik_headers.insert("x-forwarded-proto", "https".parse().unwrap());
        traefik_headers.insert("x-forwarded-host", "apps.example.com".parse().unwrap());
        traefik_headers.insert("x-forwarded-for", "203.0.113.88".parse().unwrap());
        let ctx_traefik = RequestContext::from_headers(
            &traefik_cfg,
            IpAddr::V4(Ipv4Addr::new(10, 42, 0, 15)),
            &traefik_headers,
        );
        assert!(ctx_traefik.is_trusted_proxy);
        assert!(ctx_traefik.is_https);
        assert_eq!(
            ctx_traefik.effective_origin().as_deref(),
            Some("https://apps.example.com")
        );

        // 5. Tailscale Serve (::1 and 100.64.0.0/10 CGNAT).
        let ts_cfg = ProxyConfig::default().apply_general(&GeneralSettings {
            public_url: "https://box.tail1234.ts.net".to_string(),
            trusted_proxies: vec![
                "127.0.0.1/32".into(),
                "::1/128".into(),
                "172.16.0.0/12".into(),
                "100.64.0.0/10".into(),
            ],
            ..Default::default()
        });
        let mut ts_headers = HeaderMap::new();
        ts_headers.insert("host", "box.tail1234.ts.net".parse().unwrap());
        ts_headers.insert("x-forwarded-proto", "https".parse().unwrap());
        ts_headers.insert("x-forwarded-for", "100.101.102.103".parse().unwrap());
        let ctx_ts = RequestContext::from_headers(
            &ts_cfg,
            IpAddr::V4(Ipv4Addr::new(100, 64, 0, 5)),
            &ts_headers,
        );
        assert!(ctx_ts.is_trusted_proxy);
        assert!(ctx_ts.is_https);
        assert_eq!(
            ctx_ts.effective_origin().as_deref(),
            Some("https://box.tail1234.ts.net")
        );
    }

    #[test]
    fn sanitize_frame_ancestors_enforces_strict_validation_in_apply_general() {
        let cfg = ProxyConfig::default().apply_general(&GeneralSettings {
            frame_ancestors: "*".to_string(),
            ..Default::default()
        });
        assert_eq!(cfg.frame_ancestors, "'self'");
        assert_eq!(
            cfg.frame_options_header
                .as_ref()
                .and_then(|v| v.to_str().ok()),
            Some("SAMEORIGIN")
        );

        let cfg_js = ProxyConfig::default().apply_general(&GeneralSettings {
            frame_ancestors: "'self' javascript:alert(1)".to_string(),
            ..Default::default()
        });
        assert_eq!(cfg_js.frame_ancestors, "'self'");
    }

    #[test]
    fn parse_public_url_strict_rejects_credentials_query_and_fragment() {
        assert!(parse_public_url_strict("https://user:pass@marquee.example.com").is_err());
        assert!(parse_public_url_strict("https://marquee.example.com/app?foo=bar").is_err());
        assert!(parse_public_url_strict("https://marquee.example.com/app#frag").is_err());
        assert_eq!(
            parse_public_url_strict("https://marquee.example.com:443/app/").unwrap(),
            (
                Some("https://marquee.example.com".to_string()),
                "/app".to_string(),
                true
            )
        );
    }

    #[test]
    fn from_env_and_general_falls_back_per_field_on_partial_corruption() {
        let cfg = ProxyConfig::from_env_and_general(Some(&GeneralSettings {
            public_url: "https://valid.example.com/media".to_string(),
            trusted_proxies: vec!["172.16.0.0/12".to_string()],
            frame_ancestors: "*".to_string(), // invalid!
            ..Default::default()
        }));
        assert_eq!(cfg.public_origin.as_deref(), Some("https://valid.example.com"));
        assert_eq!(cfg.base_path, "/media");
        assert_eq!(cfg.trusted_proxies.len(), 1);
        assert_eq!(cfg.frame_ancestors, "'self'");
    }

    #[test]
    fn xff_stops_at_malformed_entry_and_host_rejects_comma_injection() {
        let cfg = ProxyConfig::default().apply_general(&GeneralSettings {
            trusted_proxies: vec!["172.16.0.0/12".to_string()],
            ..Default::default()
        });
        let peer = IpAddr::V4(Ipv4Addr::new(172, 18, 0, 2));

        // Attacker injects spoofed IP + malformed garbage; parser must NOT skip garbage into 9.9.9.9.
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "9.9.9.9, not-an-ip".parse().unwrap());
        headers.insert("host", "evil.com, good.com".parse().unwrap());
        headers.insert("user-agent", "Mozilla/5.0\tTest".parse().unwrap());
        let ctx = RequestContext::from_headers(&cfg, peer, &headers);
        assert_eq!(ctx.client_ip, Some(peer));
        assert_eq!(ctx.effective_host, None);
        assert_eq!(ctx.user_agent.as_deref(), Some("Mozilla/5.0Test"));
    }

    #[test]
    fn env_proxy_defaults_are_preserved_when_general_settings_save_empty_fields() {
        let startup = ProxyConfig::from_env_values_and_general(
            Some("https://marquee.env.example/app"),
            Some("172.16.0.0/12, 10.0.0.0/8"),
            Some("'self' https://dash.env.example"),
            false,
            Some(&GeneralSettings {
                log_level: "debug".to_string(),
                ..Default::default()
            }),
        );
        assert_eq!(
            startup.public_origin.as_deref(),
            Some("https://marquee.env.example")
        );
        assert_eq!(startup.base_path, "/app");
        assert_eq!(startup.trusted_proxies.len(), 2);
        assert_eq!(startup.frame_ancestors, "'self' https://dash.env.example");

        // Live reload with an unrelated settings update (empty proxy fields) must keep env defaults.
        let reloaded = startup.apply_general(&GeneralSettings {
            instance_name: "Renamed".to_string(),
            log_level: "warn".to_string(),
            ..Default::default()
        });
        assert_eq!(
            reloaded.public_origin.as_deref(),
            Some("https://marquee.env.example")
        );
        assert_eq!(reloaded.base_path, "/app");
        assert_eq!(reloaded.trusted_proxies.len(), 2);
        assert_eq!(reloaded.frame_ancestors, "'self' https://dash.env.example");
    }

    #[test]
    fn effective_host_prefers_public_url_then_host_over_injected_xfh() {
        let cfg_no_public = ProxyConfig::from_env_values_and_general(
            None,
            Some("172.16.0.0/12"),
            None,
            false,
            None,
        );
        let peer = IpAddr::V4(Ipv4Addr::new(172, 18, 0, 2));

        // Client injects X-Forwarded-Host: evil.com while Caddy/Nginx forwards real Host.
        let mut h = HeaderMap::new();
        h.insert("host", "media.local".parse().unwrap());
        h.insert("x-forwarded-host", "evil.example.com".parse().unwrap());
        h.insert("x-forwarded-proto", "https".parse().unwrap());
        let ctx = RequestContext::from_headers(&cfg_no_public, peer, &h);
        assert_eq!(ctx.effective_host.as_deref(), Some("media.local"));

        // Only falls back to X-Forwarded-Host when Host is absent.
        let mut no_host = HeaderMap::new();
        no_host.insert("x-forwarded-host", "fallback.local".parse().unwrap());
        no_host.insert("x-forwarded-proto", "https".parse().unwrap());
        let ctx_fb = RequestContext::from_headers(&cfg_no_public, peer, &no_host);
        assert_eq!(ctx_fb.effective_host.as_deref(), Some("fallback.local"));

        // When PUBLIC_URL is configured, PUBLIC_URL host wins over internal Host and injected XFH.
        let cfg_with_public = ProxyConfig::from_env_values_and_general(
            Some("https://public.example.com:8443"),
            Some("172.16.0.0/12"),
            None,
            false,
            None,
        );
        let mut h2 = HeaderMap::new();
        h2.insert("host", "marquee:9898".parse().unwrap());
        h2.insert("x-forwarded-host", "evil.example.com".parse().unwrap());
        h2.insert("x-forwarded-proto", "https".parse().unwrap());
        let ctx_pub = RequestContext::from_headers(&cfg_with_public, peer, &h2);
        assert_eq!(
            ctx_pub.effective_host.as_deref(),
            Some("public.example.com:8443")
        );
        // Direct LAN request arriving via a Docker NAT gateway inside TRUSTED_PROXIES carries
        // no forwarding headers: preserve real `Host` so same-origin LAN access works alongside PUBLIC_URL.
        let mut h_lan = HeaderMap::new();
        h_lan.insert("host", "192.168.1.50:9897".parse().unwrap());
        let ctx_lan = RequestContext::from_headers(&cfg_with_public, peer, &h_lan);
        assert_eq!(ctx_lan.effective_host.as_deref(), Some("192.168.1.50:9897"));
        assert_eq!(
            ctx_lan.effective_origin().as_deref(),
            Some("http://192.168.1.50:9897")
        );
        assert!(!ctx_lan.is_https);
    }

    #[test]
    fn x_forwarded_proto_aligns_with_trusted_proxy_hops_and_blocks_spoofing() {
        let cfg = ProxyConfig::from_env_values_and_general(
            None,
            Some("172.16.0.0/12, 10.0.0.0/8"),
            None,
            false,
            None,
        );
        let inner_proxy = IpAddr::V4(Ipv4Addr::new(172, 18, 0, 2));

        // 2-hop trusted chain: edge proxy (10.0.0.5) terminated TLS -> inner HTTP proxy (172.18.0.2).
        let mut two_hop = HeaderMap::new();
        two_hop.insert("x-forwarded-for", "203.0.113.10, 10.0.0.5".parse().unwrap());
        two_hop.insert("x-forwarded-proto", "https, http".parse().unwrap());
        let ctx_two = RequestContext::from_headers(&cfg, inner_proxy, &two_hop);
        assert!(ctx_two.is_https);
        assert_eq!(
            ctx_two.client_ip,
            Some("203.0.113.10".parse::<IpAddr>().unwrap())
        );

        // 1-hop trusted proxy: untrusted client spoofs `https` over plain HTTP -> `https, http`.
        let mut spoofed_one_hop = HeaderMap::new();
        spoofed_one_hop.insert("x-forwarded-for", "203.0.113.10".parse().unwrap());
        spoofed_one_hop.insert("x-forwarded-proto", "https, http".parse().unwrap());
        let ctx_spoof_one = RequestContext::from_headers(&cfg, inner_proxy, &spoofed_one_hop);
        assert!(!ctx_spoof_one.is_https);

        // 2-hop trusted proxy: untrusted client spoofs `https` over plain HTTP -> `https, http, http`.
        let mut spoofed_two_hop = HeaderMap::new();
        spoofed_two_hop.insert("x-forwarded-for", "203.0.113.10, 10.0.0.5".parse().unwrap());
        spoofed_two_hop.insert("x-forwarded-proto", "https, http, http".parse().unwrap());
        let ctx_spoof_two = RequestContext::from_headers(&cfg, inner_proxy, &spoofed_two_hop);
        assert!(!ctx_spoof_two.is_https);
    }

    #[test]
    fn obs_text_bytes_on_left_do_not_poison_rightmost_proxy_xff_or_xfp() {
        use axum::http::HeaderValue;

        let cfg = ProxyConfig::from_env_values_and_general(
            None,
            Some("172.16.0.0/12, 10.0.0.0/8"),
            None,
            false,
            None,
        );
        let peer = IpAddr::V4(Ipv4Addr::new(172, 18, 0, 2));

        // Attacker prepends non-UTF-8 obs-text byte in XFF and XFP; trusted proxy appends real values.
        let mut h = HeaderMap::new();
        h.insert(
            "x-forwarded-for",
            HeaderValue::from_bytes(b"\x80, 198.51.100.7").unwrap(),
        );
        h.insert(
            "x-forwarded-proto",
            HeaderValue::from_bytes(b"\x80, https").unwrap(),
        );
        let ctx = RequestContext::from_headers(&cfg, peer, &h);
        assert_eq!(
            ctx.client_ip,
            Some("198.51.100.7".parse::<IpAddr>().unwrap())
        );
        assert!(ctx.is_https);

        // Two-hop chain with obs-text in an earlier header still resolves rightmost client IP
        // and does not walk past malformed obs-text into spoofed entries to its left.
        let mut h2 = HeaderMap::new();
        h2.append(
            "x-forwarded-for",
            HeaderValue::from_bytes(b"9.9.9.9, \x80").unwrap(),
        );
        h2.append(
            "x-forwarded-for",
            HeaderValue::from_bytes(b"10.0.0.5").unwrap(),
        );
        let ctx2 = RequestContext::from_headers(&cfg, peer, &h2);
        assert_eq!(
            ctx2.client_ip,
            Some("10.0.0.5".parse::<IpAddr>().unwrap()),
            "must stop at obs-text byte rather than walking past into spoofed 9.9.9.9"
        );
    }
}
