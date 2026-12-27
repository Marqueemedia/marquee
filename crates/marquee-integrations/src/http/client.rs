//! Pooled `rustls` HTTP client factory, custom CA loading, and secret session caches.
//!
//! Owns `HttpClientFactory`, `cache_secret_digest`, `configured_env_proxy_url`, and
//! `load_custom_certs`. Does *not* own body-size readers (`http::body`), SSRF policy (`http::ssrf`),
//! or secret redaction (`http::redact`).
//! Invariants: instance-owned state (zero globals), explicit opt-in proxies only (env vars are
//! ignored unless callers explicitly pass `configured_env_proxy_url()`), and `dns_resolver` does
//! *not* intercept literal-IP URLs so callers must always run pre-flight `reject_cloud_metadata_url`.

use std::collections::HashMap;
use std::future::ready;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use anyhow::{Context, Result};
use moka::future::Cache;
use moka::ops::compute::{CompResult, Op};
use reqwest::{Certificate, Client, Proxy};
use secrecy::{ExposeSecret, SecretString};
use sha2::{Digest, Sha256};

use super::ssrf::{
    MetadataSafeDnsResolver, PublicOnlyDnsResolver, SsrfBlockedError, is_public_origin_url,
    reject_cloud_metadata_proxy_url, reject_cloud_metadata_url,
};

const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(20);
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CUSTOM_CERT_BYTES: u64 = 1024 * 1024;
const MAX_CUSTOM_CERT_FILES: usize = 64;

/// Hash a sensitive string with SHA-256 (for cache keys without retaining raw secrets).
pub fn cache_secret_digest(raw: &str) -> String {
    let mut h = Sha256::new();
    h.update(raw.as_bytes());
    hex::encode(h.finalize())
}

/// Weak-reference lock table so live single-flight `Arc<tokio::sync::Mutex<()>>` locks can
/// never be evicted under capacity pressure while a caller holds them.
#[derive(Default)]
struct LiveLockMap {
    inner: Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>,
}

impl LiveLockMap {
    fn get_or_create(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = map.get(key).and_then(Weak::upgrade) {
            return existing;
        }
        // Prune dead weak entries opportunistically to keep memory bounded.
        if map.len() >= 128 {
            map.retain(|_, v| v.strong_count() > 0);
        }
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        map.insert(key.to_string(), Arc::downgrade(&lock));
        lock
    }
}

/// Shared outbound HTTP client factory supporting:
/// - Connection pool & TLS session reuse across cached `reqwest::Client` handles
/// - Explicit opt-in outbound proxy URLs (including SOCKS5h for Gluetun/VPN; ambient
///   `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY` env vars are ignored unless explicitly passed via
///   [`configured_env_proxy_url`])
/// - Bounded loading of custom CA certificates (`.pem`/`.crt`/`.cer`) from `$CONFIG_DIR/certs/`
/// - Per-integration TLS verification override and `SecretString`-wrapped session caches
///
/// Note: `reqwest`/`hyper` skips custom `dns_resolver` hooks for literal-IP URLs, so callers
/// must still enforce pre-flight `reject_cloud_metadata_url` (or `validate_base_url`).
#[derive(Clone)]
pub struct HttpClientFactory {
    certs_dir: PathBuf,
    custom_certs: Vec<Certificate>,
    loaded_cert_files: Vec<String>,
    cached_default_redirects: Option<Client>,
    cached_default_no_redirects: Option<Client>,
    cached_public_only_no_redirects: Option<Client>,
    cached_insecure_redirects: Option<Client>,
    cached_insecure_no_redirects: Option<Client>,
    /// Keyed by `(allow_insecure_tls, public_only, proxy_digest)`.
    proxy_clients: Cache<(bool, bool, String), Client>,
    session_cache: Cache<String, SecretString>,
    session_locks: Arc<LiveLockMap>,
    long_session_cache: Cache<String, SecretString>,
    long_session_locks: Arc<LiveLockMap>,
}

impl std::fmt::Debug for HttpClientFactory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpClientFactory")
            .field("certs_dir", &self.certs_dir)
            .field("loaded_cert_files", &self.loaded_cert_files)
            .finish_non_exhaustive()
    }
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
            cached_public_only_no_redirects: None,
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
            session_locks: Arc::new(LiveLockMap::default()),
            long_session_cache: Cache::builder()
                .max_capacity(64)
                .time_to_live(Duration::from_secs(24 * 3600))
                .build(),
            long_session_locks: Arc::new(LiveLockMap::default()),
        };
        factory.cached_default_redirects = factory
            .build_fresh(false, None, true)
            .map_err(|e| tracing::error!(error = %e, "failed to build default redirect HTTP client"))
            .ok();
        factory.cached_default_no_redirects = factory
            .build_fresh(false, None, false)
            .map_err(|e| tracing::error!(error = %e, "failed to build default HTTP client"))
            .ok();
        factory.cached_public_only_no_redirects = factory
            .build_public_only_fresh(false, None)
            .map_err(|e| tracing::error!(error = %e, "failed to build public-only HTTP client"))
            .ok();
        factory.cached_insecure_redirects = factory
            .build_fresh(true, None, true)
            .map_err(|e| tracing::error!(error = %e, "failed to build insecure redirect HTTP client"))
            .ok();
        factory.cached_insecure_no_redirects = factory
            .build_fresh(true, None, false)
            .map_err(|e| tracing::error!(error = %e, "failed to build insecure HTTP client"))
            .ok();
        factory
    }

    pub fn certs_dir(&self) -> &Path {
        &self.certs_dir
    }

    pub fn loaded_cert_files(&self) -> &[String] {
        &self.loaded_cert_files
    }

    pub async fn cached_session_get(&self, key: &str) -> Option<String> {
        self.session_cache
            .get(key)
            .await
            .map(|s| s.expose_secret().to_string())
    }

    pub async fn cached_session_put(&self, key: String, value: String) {
        self.session_cache
            .insert(key, SecretString::from(value))
            .await;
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
                    Some(entry) if entry.value().expose_secret() == expected => Op::Remove,
                    _ => Op::Nop,
                })
            })
            .await;
        matches!(res, CompResult::Removed(_))
    }

    pub async fn cached_long_session_get(&self, key: &str) -> Option<String> {
        self.long_session_cache
            .get(key)
            .await
            .map(|s| s.expose_secret().to_string())
    }

    pub async fn cached_long_session_put(&self, key: String, value: String) {
        self.long_session_cache
            .insert(key, SecretString::from(value))
            .await;
    }

    pub async fn cached_long_session_invalidate(&self, key: &str) {
        self.long_session_cache.invalidate(key).await;
    }

    /// Returns a shared per-key single-flight mutex owned by this `HttpClientFactory` so
    /// concurrent download-client calls coalesce login and CSRF/session-ID negotiation.
    pub async fn session_lock(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.session_locks.get_or_create(key)
    }

    /// Returns a shared per-key single-flight mutex owned by this `HttpClientFactory` so
    /// concurrent short-lived clients (e.g. `SettingsService::tvdb_client()`) coalesce logins.
    pub async fn long_session_lock(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.long_session_locks.get_or_create(key)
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
                    Some(entry) if entry.value().expose_secret() == expected => Op::Remove,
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
            .try_get_with(key, async {
                self.build_fresh(allow_insecure_tls, Some(proxy_str), false)
            })
            .await
            .map_err(|arc_err| anyhow::anyhow!("{arc_err}"))
    }

    /// Returns a pooled no-redirect HTTP client pinned to `PublicOnlyDnsResolver` so
    /// public-origin fetches and redirects cannot pivot to private/loopback IPs via DNS rebinding.
    pub async fn get_or_build_public_only_no_redirects(
        &self,
        allow_insecure_tls: bool,
        explicit_proxy: Option<&str>,
    ) -> Result<Client> {
        let clean_proxy = explicit_proxy.map(str::trim).filter(|s| !s.is_empty());
        if !allow_insecure_tls && clean_proxy.is_none() {
            return self.build_public_only_no_redirects();
        }
        if let Some(proxy_str) = clean_proxy {
            reject_cloud_metadata_proxy_url(proxy_str)
                .context("Explicit proxy URL failed SSRF validation")?;
        }
        let key = (
            allow_insecure_tls,
            true,
            clean_proxy.map(cache_secret_digest).unwrap_or_default(),
        );
        self.proxy_clients
            .try_get_with(key, async {
                self.build_public_only_fresh(allow_insecure_tls, clean_proxy)
            })
            .await
            .map_err(|arc_err| anyhow::anyhow!("{arc_err}"))
    }

    /// Returns a pooled no-redirect HTTP client pinned to `PublicOnlyDnsResolver` so
    /// public-origin feed fetches cannot pivot to private/loopback IPs via DNS rebinding.
    pub fn build_public_only_no_redirects(&self) -> Result<Client> {
        if let Some(client) = self.cached_public_only_no_redirects.as_ref() {
            return Ok(client.clone());
        }
        self.build_public_only_fresh(false, None)
    }

    fn build_public_only_fresh(
        &self,
        allow_insecure_tls: bool,
        explicit_proxy: Option<&str>,
    ) -> Result<Client> {
        let mut builder = Client::builder()
            .user_agent(format!("Marquee/{}", env!("CARGO_PKG_VERSION")))
            .timeout(DEFAULT_READ_TIMEOUT)
            .read_timeout(DEFAULT_READ_TIMEOUT)
            .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
            .dns_resolver(Arc::new(PublicOnlyDnsResolver))
            .redirect(reqwest::redirect::Policy::none());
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
            builder = builder.no_proxy();
        }
        builder
            .build()
            .context("Failed to build public-only outbound HTTP client")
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
                let next = attempt.url();
                if let Err(err) = reject_cloud_metadata_url(next.as_str()) {
                    return attempt.error(SsrfBlockedError(err.to_string()));
                }
                if !next.username().is_empty() || next.password().is_some() {
                    return attempt.error(SsrfBlockedError(
                        "Redirect URL must not contain embedded credentials".to_string(),
                    ));
                }
                if let Some(prev) = attempt.previous().last() {
                    if prev.scheme() == "https" && next.scheme() != "https" {
                        return attempt.error(SsrfBlockedError(
                            "Blocked HTTPS-to-HTTP redirect downgrade".to_string(),
                        ));
                    }
                    if is_public_origin_url(prev) && !is_public_origin_url(next) {
                        return attempt.error(SsrfBlockedError(
                            "Blocked redirect from public origin to private or local host"
                                .to_string(),
                        ));
                    }
                }
                attempt.follow()
            })
        } else {
            reqwest::redirect::Policy::none()
        };

        let mut builder = Client::builder()
            .user_agent(format!("Marquee/{}", env!("CARGO_PKG_VERSION")))
            .timeout(DEFAULT_READ_TIMEOUT)
            .read_timeout(DEFAULT_READ_TIMEOUT)
            .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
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
/// (upper or lower case) when non-empty. Note: callers must opt in explicitly and `NO_PROXY` is
/// not evaluated by this helper.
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

    let mut cert_paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase)
                .is_some_and(|ext| matches!(ext.as_str(), "pem" | "crt" | "cer"))
        })
        .collect();
    cert_paths.sort();

    for path in cert_paths.into_iter().take(MAX_CUSTOM_CERT_FILES) {
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_CUSTOM_CERT_BYTES {
            tracing::warn!(
                path = %path.display(),
                size = meta.len(),
                "skipping non-regular or oversized CA certificate file"
            );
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
    use crate::http::is_ssrf_blocked_error;

    #[tokio::test]
    async fn redirect_policy_blocks_302_to_metadata_alternate_encodings_and_file_scheme() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let srv = MockServer::start().await;
        let cases = [
            ("/redir-imds", "http://169.254.169.254/latest/meta-data/"),
            ("/redir-decimal", "http://2852039166/latest/meta-data/"),
            (
                "/redir-ipv6-mapped",
                "http://[::ffff:169.254.169.254]/latest/",
            ),
            ("/redir-gcp", "http://metadata.google.internal/"),
            ("/redir-creds", "http://user:pass@127.0.0.1:8080/secret"),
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

        // Redirects to non-HTTP schemes like file:// are never followed.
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

        // No-redirect client stops at 302 without following Location.
        let no_redir_client = factory.build_no_redirects(false, None).unwrap();
        let resp = no_redir_client
            .get(format!("{}/redir-imds", srv.uri()))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::FOUND);

        // Proxy factory accepts socks5h and blocks metadata/file proxies.
        assert!(
            factory
                .build_no_redirects(false, Some("socks5h://127.0.0.1:1080"))
                .is_ok()
        );
        assert!(
            factory
                .build_no_redirects(false, Some("socks5://169.254.169.254:1080"))
                .is_err()
        );
        assert!(
            factory
                .build_no_redirects(false, Some("file:///etc/passwd"))
                .is_err()
        );
        // Debug representation never leaks secrets.
        factory
            .cached_session_put("k".to_string(), "super-secret-token".to_string())
            .await;
        assert!(!format!("{factory:?}").contains("super-secret-token"));
    }

    #[tokio::test]
    async fn session_lock_remains_same_arc_while_held() {
        let factory = HttpClientFactory::new_default();
        let l1 = factory.session_lock("client:1").await;
        let l2 = factory.session_lock("client:1").await;
        assert!(Arc::ptr_eq(&l1, &l2));
    }
}
