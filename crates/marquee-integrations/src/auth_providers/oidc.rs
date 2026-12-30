//! OpenID Connect (OIDC) HTTP client adapter.
//!
//! Owns outbound OIDC Discovery (`.well-known/openid-configuration` with 15-minute TTL cache),
//! Authorization Code + PKCE token exchange (supporting both `client_secret_post` and
//! `client_secret_basic` based on `token_endpoint_auth_methods_supported`), JWKS fetching, and
//! UserInfo fetching.
//! Does *not* own cryptographic JWS verification, PKCE state storage, or Marquee user/session
//! provisioning (`marquee-core::external_auth::oidc`).
//!
//! # Security Invariants
//! - Uses `HttpClientFactory::get_or_build_no_redirects` + `reject_cloud_metadata_url` pre-flight
//!   on every endpoint URL (discovery, token, JWKS, userinfo).
//! - Caps response bodies with `read_limited_json` (`SMALL_MAX_RESPONSE_BYTES`).
//! - Strips URLs from all transport errors (`e.without_url()`).
//! - Encodes `client_secret_basic` credentials per RFC 6749 §2.3.1 (form-URL-encode before Base64).

use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use moka::future::Cache;
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::Value;

use crate::http::{
    HttpClientFactory, SMALL_MAX_RESPONSE_BYTES, SsrfBlockedError, is_non_public_ip,
    is_public_origin_url, read_limited_json, redact_urls_in_text, reject_cloud_metadata_url,
    validate_base_url,
};

fn is_ssrf_blocked(err: &(dyn std::error::Error + 'static)) -> bool {
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(err);
    while let Some(e) = cur {
        if e.is::<SsrfBlockedError>() {
            return true;
        }
        cur = e.source();
    }
    false
}

fn map_reqwest_oidc_error(action: &str, err: reqwest::Error) -> OidcHttpError {
    if is_ssrf_blocked(&err) {
        OidcHttpError::SsrfBlocked(format!("{action} blocked by SSRF protection"))
    } else {
        OidcHttpError::External(format!("{action}: {}", err.without_url()))
    }
}

fn encode_basic_auth_rfc6749(client_id: &str, client_secret: &str) -> String {
    let enc_id: String = url::form_urlencoded::byte_serialize(client_id.as_bytes()).collect();
    let enc_sec: String = url::form_urlencoded::byte_serialize(client_secret.as_bytes()).collect();
    format!(
        "Basic {}",
        BASE64_STANDARD.encode(format!("{enc_id}:{enc_sec}"))
    )
}

const DEFAULT_DISCOVERY_TTL: Duration = Duration::from_secs(900);

/// Token endpoint authentication method selected from OIDC discovery metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OidcTokenAuthMethod {
    ClientSecretPost,
    ClientSecretBasic,
}

/// Raw OIDC Discovery document (`.well-known/openid-configuration`).
#[derive(Debug, Clone, Deserialize)]
pub struct OidcDiscoveryDoc {
    #[serde(default)]
    pub issuer: Option<String>,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    #[serde(default)]
    pub userinfo_endpoint: Option<String>,
    #[serde(default)]
    pub jwks_uri: Option<String>,
    #[serde(default)]
    pub token_endpoint_auth_methods_supported: Option<Vec<String>>,
    /// Set by [`OidcHttpClient::fetch_discovery`] based on the peer IP actually connected to
    /// when fetching `.well-known/openid-configuration`. `true` for globally routable public
    /// IdPs (enforcing public-only backchannels to block public-to-private SSRF pivots);
    /// `false` for homelab LAN/Docker/split-horizon DNS issuers.
    #[serde(skip)]
    pub issuer_resolved_public: bool,
}

impl OidcDiscoveryDoc {
    /// Picks `client_secret_basic` when advertised and `client_secret_post` is not listed,
    /// defaulting to `client_secret_post` for backwards compatibility with IdPs that omit
    /// `token_endpoint_auth_methods_supported` or support both.
    pub fn preferred_token_auth_method(&self) -> OidcTokenAuthMethod {
        let Some(ref methods) = self.token_endpoint_auth_methods_supported else {
            return OidcTokenAuthMethod::ClientSecretPost;
        };
        let supports_post = methods.iter().any(|m| m.eq_ignore_ascii_case("client_secret_post"));
        let supports_basic = methods.iter().any(|m| m.eq_ignore_ascii_case("client_secret_basic"));
        if supports_basic && !supports_post {
            OidcTokenAuthMethod::ClientSecretBasic
        } else {
            OidcTokenAuthMethod::ClientSecretPost
        }
    }
}

/// Raw OIDC Token endpoint JSON response.
#[derive(Clone, Deserialize)]
pub struct OidcTokenResponse {
    #[serde(default)]
    pub access_token: Option<String>,
    #[serde(default)]
    pub id_token: Option<String>,
}

impl std::fmt::Debug for OidcTokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OidcTokenResponse")
            .field(
                "access_token",
                &self.access_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("id_token", &self.id_token.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

/// Parameters for Authorization Code + PKCE token exchange.
pub struct OidcTokenExchangeRequest<'a> {
    pub token_endpoint: &'a str,
    pub code: &'a str,
    pub redirect_uri: &'a str,
    pub client_id: &'a str,
    pub client_secret: Option<&'a str>,
    pub code_verifier: &'a str,
    pub auth_method: OidcTokenAuthMethod,
    pub allow_insecure_tls: bool,
    /// When `true` (public IdP), enforces `PublicOnlyDnsResolver` so a public issuer cannot
    /// DNS-rebind or pivot token exchange onto private LAN/Docker/loopback addresses.
    pub require_public: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum OidcHttpError {
    #[error("{0}")]
    Validation(String),
    #[error("{0}")]
    Unauthorized(String),
    #[error("{0}")]
    SsrfBlocked(String),
    #[error("{message}")]
    HttpStatus { status: u16, message: String },
    #[error("{0}")]
    External(String),
}

fn validate_backchannel_url_preflight(
    raw_url: &str,
    require_public: bool,
) -> std::result::Result<(), OidcHttpError> {
    reject_cloud_metadata_url(raw_url).map_err(|e| OidcHttpError::SsrfBlocked(e.to_string()))?;
    if require_public {
        let parsed = url::Url::parse(raw_url.trim()).map_err(|e| {
            OidcHttpError::SsrfBlocked(format!("Invalid OIDC backchannel URL: {e}"))
        })?;
        if !is_public_origin_url(&parsed) {
            return Err(OidcHttpError::SsrfBlocked(
                "Blocked OIDC backchannel request to non-public IP or local host".to_string(),
            ));
        }
    }
    Ok(())
}

/// Result returned by [`OidcHttpClient::fetch_discovery`].
pub struct OidcDiscoveryFetch {
    pub validated_issuer: String,
    pub doc: OidcDiscoveryDoc,
    pub from_cache: bool,
}

/// Instance-owned OIDC HTTP client with a 15-minute discovery document cache.
#[derive(Clone)]
pub struct OidcHttpClient {
    http: HttpClientFactory,
    discovery_cache: Cache<(String, bool), OidcDiscoveryDoc>,
}

impl OidcHttpClient {
    pub fn new(http: HttpClientFactory) -> Self {
        Self::with_discovery_ttl(http, DEFAULT_DISCOVERY_TTL)
    }

    pub fn with_discovery_ttl(http: HttpClientFactory, ttl: Duration) -> Self {
        Self {
            http,
            discovery_cache: Cache::builder()
                .max_capacity(64)
                .time_to_live(ttl)
                .build(),
        }
    }

    pub fn clear_discovery_cache(&self) {
        self.discovery_cache.invalidate_all();
    }

    /// Stores a discovery document in the cache only after callers validate issuer, endpoints,
    /// HTTPS downgrade, and SSRF invariants.
    pub async fn cache_validated_discovery(
        &self,
        validated_issuer: &str,
        allow_insecure_tls: bool,
        doc: OidcDiscoveryDoc,
    ) {
        self.discovery_cache
            .insert((validated_issuer.to_string(), allow_insecure_tls), doc)
            .await;
    }

    async fn client_for_backchannel(
        &self,
        require_public: bool,
        allow_insecure_tls: bool,
    ) -> std::result::Result<reqwest::Client, OidcHttpError> {
        let res = if require_public {
            self.http
                .get_or_build_public_only_no_redirects(allow_insecure_tls, None)
                .await
        } else {
            self.http
                .get_or_build_no_redirects(allow_insecure_tls, None)
                .await
        };
        res.map_err(|e| OidcHttpError::External(redact_urls_in_text(&e.to_string())))
    }

    /// Fetches `{issuer}/.well-known/openid-configuration` (returns [`OidcDiscoveryFetch`]).
    /// Callers must invoke [`Self::cache_validated_discovery`] only on cache misses
    /// (`!fetched.from_cache && !bypass_cache`) so hits do not reset the 15-minute TTL.
    ///
    /// Uses `MetadataSafeDnsResolver` for the admin-configured issuer URL so split-horizon DNS
    /// and Docker network aliases (e.g. `https://auth.example.com` resolving to LAN/Docker IPs)
    /// work seamlessly while still blocking cloud metadata / link-local ranges, and records
    /// `doc.issuer_resolved_public` from the actual connected peer IP so public IdPs still have
    /// strict public-only SSRF enforcement on all discovered backchannel endpoints.
    pub async fn fetch_discovery(
        &self,
        issuer_url: &str,
        allow_insecure_tls: bool,
        bypass_cache: bool,
    ) -> std::result::Result<OidcDiscoveryFetch, OidcHttpError> {
        let raw_issuer = issuer_url.trim().trim_end_matches('/');
        if raw_issuer.is_empty() {
            return Err(OidcHttpError::Validation(
                "OIDC issuer_url is required".to_string(),
            ));
        }
        let validated_issuer = validate_base_url(raw_issuer, "").map_err(|e| {
            if is_ssrf_blocked(e.as_ref()) {
                OidcHttpError::SsrfBlocked(e.to_string())
            } else {
                OidcHttpError::Validation(e.to_string())
            }
        })?;

        let cache_key = (validated_issuer.clone(), allow_insecure_tls);
        if !bypass_cache && let Some(cached) = self.discovery_cache.get(&cache_key).await {
            return Ok(OidcDiscoveryFetch {
                validated_issuer,
                doc: cached,
                from_cache: true,
            });
        }

        let discovery_url = format!("{validated_issuer}/.well-known/openid-configuration");
        let client = self
            .client_for_backchannel(false, allow_insecure_tls)
            .await?;

        let res = client
            .get(&discovery_url)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| map_reqwest_oidc_error("OIDC discovery failed", e))?;

        let issuer_resolved_public = match res.remote_addr() {
            Some(addr) => !is_non_public_ip(addr.ip()),
            None => url::Url::parse(&discovery_url)
                .ok()
                .is_some_and(|u| is_public_origin_url(&u)),
        };

        if !res.status().is_success() {
            return Err(OidcHttpError::HttpStatus {
                status: res.status().as_u16(),
                message: format!("OIDC discovery returned HTTP {}", res.status()),
            });
        }
        let mut doc: OidcDiscoveryDoc = read_limited_json(res, SMALL_MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| {
                OidcHttpError::External(format!("Invalid OIDC discovery document: {e}"))
            })?;
        doc.issuer_resolved_public = issuer_resolved_public;

        Ok(OidcDiscoveryFetch {
            validated_issuer,
            doc,
            from_cache: false,
        })
    }

    /// Exchanges an authorization code + PKCE verifier at `token_endpoint`, using either
    /// `client_secret_basic` (HTTP Basic Auth) or `client_secret_post` (form body).
    pub async fn exchange_code(
        &self,
        req: OidcTokenExchangeRequest<'_>,
    ) -> std::result::Result<OidcTokenResponse, OidcHttpError> {
        validate_backchannel_url_preflight(req.token_endpoint, req.require_public)?;
        let client = self
            .client_for_backchannel(req.require_public, req.allow_insecure_tls)
            .await?;

        let mut form: Vec<(&str, &str)> = vec![
            ("grant_type", "authorization_code"),
            ("code", req.code),
            ("redirect_uri", req.redirect_uri),
            ("code_verifier", req.code_verifier),
        ];

        let mut builder = client
            .post(req.token_endpoint)
            .header("Accept", "application/json");
        match (req.auth_method, req.client_secret.filter(|s| !s.is_empty())) {
            (OidcTokenAuthMethod::ClientSecretBasic, Some(secret)) => {
                builder = builder.header(
                    reqwest::header::AUTHORIZATION,
                    encode_basic_auth_rfc6749(req.client_id, secret),
                );
            }
            (_, Some(secret)) => {
                form.push(("client_id", req.client_id));
                form.push(("client_secret", secret));
            }
            (_, None) => {
                form.push(("client_id", req.client_id));
            }
        }

        let token_res = builder
            .form(&form)
            .send()
            .await
            .map_err(|e| map_reqwest_oidc_error("OIDC token exchange failed", e))?;

        let status = token_res.status();
        if !status.is_success() {
            if matches!(
                status,
                StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
            ) {
                return Err(OidcHttpError::Unauthorized(format!(
                    "OIDC token endpoint rejected authorization code (HTTP {status})"
                )));
            }
            return Err(OidcHttpError::HttpStatus {
                status: status.as_u16(),
                message: format!("OIDC token endpoint returned HTTP {status}"),
            });
        }

        read_limited_json(token_res, SMALL_MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| OidcHttpError::External(format!("Invalid OIDC token response: {e}")))
    }

    /// Fetches the raw JWKS JSON document from `jwks_uri`.
    pub async fn fetch_jwks_json(
        &self,
        jwks_uri: &str,
        allow_insecure_tls: bool,
        require_public: bool,
    ) -> std::result::Result<Value, OidcHttpError> {
        validate_backchannel_url_preflight(jwks_uri, require_public)?;
        let client = self
            .client_for_backchannel(require_public, allow_insecure_tls)
            .await?;

        let res = client
            .get(jwks_uri)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| map_reqwest_oidc_error("OIDC JWKS fetch failed", e))?;
        if !res.status().is_success() {
            return Err(OidcHttpError::HttpStatus {
                status: res.status().as_u16(),
                message: format!("OIDC JWKS endpoint returned HTTP {}", res.status()),
            });
        }
        read_limited_json(res, SMALL_MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| OidcHttpError::External(format!("Invalid OIDC JWKS JSON: {e}")))
    }

    /// Calls the OIDC `userinfo_endpoint` with `Authorization: Bearer <access_token>`.
    pub async fn fetch_userinfo_json(
        &self,
        userinfo_endpoint: &str,
        access_token: &str,
        allow_insecure_tls: bool,
        require_public: bool,
    ) -> std::result::Result<Value, OidcHttpError> {
        validate_backchannel_url_preflight(userinfo_endpoint, require_public)?;
        let client = self
            .client_for_backchannel(require_public, allow_insecure_tls)
            .await?;

        let res = client
            .get(userinfo_endpoint)
            .header("Accept", "application/json")
            .bearer_auth(access_token)
            .send()
            .await
            .map_err(|e| map_reqwest_oidc_error("OIDC userinfo request failed", e))?;

        let status = res.status();
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(OidcHttpError::Unauthorized(format!(
                "OIDC userinfo returned HTTP {status}"
            )));
        }
        if !status.is_success() {
            return Err(OidcHttpError::HttpStatus {
                status: status.as_u16(),
                message: format!("OIDC userinfo returned HTTP {status}"),
            });
        }
        read_limited_json(res, SMALL_MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| OidcHttpError::External(format!("Invalid OIDC userinfo JSON: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wiremock::matchers::{header_regex, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    #[tokio::test]
    async fn oidc_caches_discovery_and_supports_client_secret_basic() {
        let srv = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/.well-known/openid-configuration"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "issuer": srv.uri(),
                "authorization_endpoint": format!("{}/auth", srv.uri()),
                "token_endpoint": format!("{}/token", srv.uri()),
                "jwks_uri": format!("{}/jwks", srv.uri()),
                "token_endpoint_auth_methods_supported": ["client_secret_basic"]
            })))
            .expect(1)
            .mount(&srv)
            .await;

        Mock::given(method("POST"))
            .and(path("/token"))
            .and(header_regex("Authorization", r"^Basic "))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "acc-1",
                "id_token": "hdr.pay.sig"
            })))
            .expect(1)
            .mount(&srv)
            .await;

        let oidc = OidcHttpClient::new(HttpClientFactory::new_default());
        let fetched1 = oidc.fetch_discovery(&srv.uri(), false, false).await.unwrap();
        assert!(!fetched1.from_cache);
        let (iss1, doc1) = (fetched1.validated_issuer, fetched1.doc);
        oidc.cache_validated_discovery(&iss1, false, doc1.clone())
            .await;
        let fetched2 = oidc.fetch_discovery(&srv.uri(), false, false).await.unwrap();
        assert!(fetched2.from_cache);
        let doc2 = fetched2.doc;
        assert_eq!(doc1.token_endpoint, doc2.token_endpoint);
        assert_eq!(
            doc1.preferred_token_auth_method(),
            OidcTokenAuthMethod::ClientSecretBasic
        );

        assert!(!doc1.issuer_resolved_public);

        let tok = oidc
            .exchange_code(OidcTokenExchangeRequest {
                token_endpoint: &doc1.token_endpoint,
                code: "code-123",
                redirect_uri: "http://localhost/cb",
                client_id: "marquee-client",
                client_secret: Some("super-secret"),
                code_verifier: "verifier-xyz",
                auth_method: doc1.preferred_token_auth_method(),
                allow_insecure_tls: false,
                require_public: doc1.issuer_resolved_public,
            })
            .await
            .unwrap();
        assert_eq!(tok.access_token.as_deref(), Some("acc-1"));

        // When require_public=true (public IdP), BOTH hostname and literal-IP loopback/RFC1918
        // backchannels must be blocked pre-flight even though reqwest skips DNS hooks on literal IPs.
        for blocked_url in [
            "http://localhost:9999/jwks",
            "http://127.0.0.1:9999/jwks",
            "https://192.168.1.50/jwks",
            "https://[::1]/jwks",
        ] {
            let blocked = oidc
                .fetch_jwks_json(blocked_url, false, true)
                .await
                .unwrap_err();
            assert!(
                matches!(blocked, OidcHttpError::SsrfBlocked(_)),
                "expected SsrfBlocked for {blocked_url}, got {blocked:?}"
            );
        }

        let blocked_token = oidc
            .exchange_code(OidcTokenExchangeRequest {
                token_endpoint: &doc1.token_endpoint,
                code: "code-123",
                redirect_uri: "http://localhost/cb",
                client_id: "marquee-client",
                client_secret: Some("super-secret"),
                code_verifier: "verifier-xyz",
                auth_method: doc1.preferred_token_auth_method(),
                allow_insecure_tls: false,
                require_public: true,
            })
            .await
            .unwrap_err();
        assert!(
            matches!(blocked_token, OidcHttpError::SsrfBlocked(_)),
            "expected SsrfBlocked for literal-IP token_endpoint, got {blocked_token:?}"
        );
    }

    #[test]
    fn basic_auth_rfc6749_form_encodes_special_chars_before_base64() {
        let hdr = encode_basic_auth_rfc6749("id:with+slash/eq=", "sec%20&+/:=");
        let encoded = hdr.strip_prefix("Basic ").unwrap();
        let decoded = String::from_utf8(BASE64_STANDARD.decode(encoded).unwrap()).unwrap();
        assert_eq!(
            decoded,
            "id%3Awith%2Bslash%2Feq%3D:sec%2520%26%2B%2F%3A%3D"
        );
    }
}
