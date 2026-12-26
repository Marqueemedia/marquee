//! Reverse-proxy trust configuration and live-reloadable `ProxyConfigHandle`.
//!
//! Owns `ProxyConfig`, `ProxyConfigHandle`, CSP header assembly, and merging env defaults with
//! persisted `GeneralSettings`.
//! Does *not* own strict field parsing/validation (`proxy::validation`) or per-request header
//! resolution (`proxy::context`).
//! Invariants: `env_frame_ancestors` applies only when persisted `frame_ancestors` is empty (so
//! operators can tighten to `'self'`); invalid restored values preserve `self.env_*` defaults.

mod context;
#[cfg(test)]
mod tests;
mod validation;

use std::net::IpAddr;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock};

use axum::http::HeaderValue;
use ipnet::IpNet;
use marquee_core::GeneralSettings;
use url::Url;

pub use self::context::{RequestContext, proxy_context_middleware};
pub use self::validation::{
    parse_public_url_strict, parse_trusted_proxies_strict, validate_frame_ancestors,
};
use self::validation::{parse_public_url, parse_trusted_proxies, sanitize_frame_ancestors};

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
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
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

impl ProxyConfig {
    pub fn from_env() -> Self {
        Self::from_env_and_general(None)
    }

    /// Builds startup `ProxyConfig` from environment variables merged with persisted
    /// `GeneralSettings` (DB values take precedence when explicitly configured, while
    /// empty persisted fields preserve non-empty environment defaults).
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
                // Only fall back to env_frame_ancestors when persisted value is empty, so an
                // explicit "'self'" tightens framing policy even when env var is set (M-18).
                let g_fa_trimmed = g.frame_ancestors.trim();
                let fa = if g_fa_trimmed.is_empty() {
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
    /// non-empty environment defaults when the corresponding persisted field is empty or invalid.
    pub fn apply_general(&self, general: &GeneralSettings) -> Self {
        let trusted_proxies = if general.trusted_proxies.iter().all(|s| s.trim().is_empty()) {
            self.env_trusted_proxies.clone()
        } else {
            match parse_trusted_proxies_strict(&general.trusted_proxies) {
                Ok(v) if !v.is_empty() => v,
                Ok(_) => self.env_trusted_proxies.clone(),
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "Ignoring invalid trusted_proxies in live reload; preserving env defaults"
                    );
                    self.env_trusted_proxies.clone()
                }
            }
        };
        let (public_origin, base_path, public_is_https) = if general.public_url.trim().is_empty() {
            (
                self.env_public_origin.clone(),
                self.env_base_path.clone(),
                self.env_public_is_https,
            )
        } else {
            match parse_public_url_strict(&general.public_url) {
                Ok(v) => v,
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "Ignoring invalid public_url in live reload; preserving env defaults"
                    );
                    (
                        self.env_public_origin.clone(),
                        self.env_base_path.clone(),
                        self.env_public_is_https,
                    )
                }
            }
        };
        let env_fa_fallback = self
            .env_frame_ancestors
            .clone()
            .unwrap_or_else(|| "'self'".to_string());
        let g_fa = general.frame_ancestors.trim();
        let frame_ancestors = if g_fa.is_empty() {
            env_fa_fallback
        } else {
            match validate_frame_ancestors(g_fa) {
                Ok(v) => v,
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "Ignoring invalid frame_ancestors in live reload; preserving env defaults"
                    );
                    env_fa_fallback
                }
            }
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
