//! Plex.tv cloud HTTP client (`PlexTvClient`) for PIN OAuth, user profile, and server resources.
//!
//! Owns [`PlexTvClient`] with `validate_base_url` defaulting empty bases to
//! [`DEFAULT_PLEX_TV_BASE_URL`] and bounded [`HttpResilience`] retries on transient failures.
//! Does *not* own PIN/discovery session storage (`plex::cloud::discovery`) or user directory
//! parsing (`plex::cloud::users`).
//! Invariant: maps 404 PIN polls to [`PlexTvError::PinExpired`] and 429/5xx resource lookups to
//! [`PlexTvError::External`] (never `Forbidden`).

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use secrecy::SecretString;
use url::form_urlencoded;

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, read_limited_json, validate_base_url,
};
use crate::resilience::HttpResilience;

use super::super::headers::{
    DEFAULT_PLEX_TV_BASE_URL, PLEX_PRODUCT, apply_plex_headers, is_valid_header_token,
};
use super::types::{
    PlexPinApiResponse, PlexPinCreated, PlexPinPollApiResponse, PlexResourceApi, PlexTvError,
    PlexUserProfile,
};

const SMALL_PLEX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

/// Unified client for Plex.tv cloud endpoints (PIN OAuth, user profile, resources, and users).
#[derive(Clone)]
pub struct PlexTvClient {
    http: HttpClientFactory,
    resilience: HttpResilience,
    api_base_url: String,
    client_identifier: String,
}

impl std::fmt::Debug for PlexTvClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlexTvClient")
            .field("api_base_url", &self.api_base_url)
            .field("client_identifier", &self.client_identifier)
            .finish()
    }
}

impl PlexTvClient {
    pub fn new(
        http: HttpClientFactory,
        api_base_url: impl Into<String>,
        client_identifier: impl Into<String>,
    ) -> Self {
        let raw = api_base_url.into();
        let trimmed = raw.trim().trim_end_matches('/');
        let effective = if trimmed.is_empty() {
            DEFAULT_PLEX_TV_BASE_URL.to_string()
        } else {
            trimmed.to_string()
        };
        Self {
            http,
            resilience: HttpResilience::new(),
            api_base_url: effective,
            client_identifier: client_identifier.into(),
        }
    }

    pub fn with_resilience(mut self, resilience: HttpResilience) -> Self {
        self.resilience = resilience;
        self
    }

    pub fn api_base_url(&self) -> &str {
        &self.api_base_url
    }

    pub fn client_identifier(&self) -> &str {
        &self.client_identifier
    }

    fn validated_base(&self) -> std::result::Result<String, PlexTvError> {
        validate_base_url(&self.api_base_url, DEFAULT_PLEX_TV_BASE_URL)
            .map_err(|e| PlexTvError::External(e.to_string()))
    }

    /// Creates a strong Plex OAuth PIN (`POST /api/v2/pins?strong=true`).
    pub async fn create_pin(&self) -> std::result::Result<PlexPinCreated, PlexTvError> {
        let base = self.validated_base()?;
        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await
            .map_err(|e| PlexTvError::External(e.to_string()))?;

        let url = format!("{base}/api/v2/pins?strong=true");
        let res = apply_plex_headers(
            client.post(&url),
            "application/json",
            &self.client_identifier,
            None,
        )
        .send()
        .await
        .map_err(|e| PlexTvError::External(format!("Plex PIN request failed: {}", e.without_url())))?;

        if !res.status().is_success() {
            return Err(PlexTvError::External(format!(
                "Plex PIN creation failed (HTTP {})",
                res.status()
            )));
        }
        let pin: PlexPinApiResponse = read_limited_json(res, SMALL_PLEX_RESPONSE_BYTES)
            .await
            .map_err(|e| PlexTvError::External(format!("Invalid Plex PIN JSON: {e}")))?;

        let mut qs = form_urlencoded::Serializer::new(String::new());
        qs.append_pair("clientID", &self.client_identifier)
            .append_pair("code", &pin.code)
            .append_pair("context[device][product]", PLEX_PRODUCT);
        let auth_url = format!("https://app.plex.tv/auth#?{}", qs.finish());

        Ok(PlexPinCreated {
            id: pin.id,
            code: pin.code,
            auth_url,
            expires_in: pin.expires_in,
        })
    }

    /// Polls a pending Plex OAuth PIN (`GET /api/v2/pins/{pin_id}?code={code}`) and returns
    /// `Some(SecretString)` once authorized.
    pub async fn poll_pin(
        &self,
        pin_id: i64,
        code: &str,
    ) -> std::result::Result<Option<SecretString>, PlexTvError> {
        let base = self.validated_base()?;
        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await
            .map_err(|e| PlexTvError::External(e.to_string()))?;

        let url = format!("{base}/api/v2/pins/{pin_id}");
        let res = self
            .resilience
            .send_with_retry("plex_tv", || {
                apply_plex_headers(
                    client.get(&url).query(&[("code", code)]),
                    "application/json",
                    &self.client_identifier,
                    None,
                )
            })
            .await
            .map_err(|e| PlexTvError::External(format!("Plex PIN poll failed: {e}")))?;

        if res.status() == StatusCode::NOT_FOUND {
            return Err(PlexTvError::PinExpired(
                "Plex sign-in PIN has expired or was not found".to_string(),
            ));
        }
        if !res.status().is_success() {
            return Err(PlexTvError::External(format!(
                "Plex PIN poll returned HTTP {}",
                res.status()
            )));
        }
        let poll: PlexPinPollApiResponse = read_limited_json(res, SMALL_PLEX_RESPONSE_BYTES)
            .await
            .map_err(|e| PlexTvError::External(format!("Invalid Plex PIN poll JSON: {e}")))?;
        Ok(poll
            .auth_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| SecretString::from(s.to_string())))
    }

    /// Fetches the authenticated Plex.tv user profile (`GET /api/v2/user`).
    pub async fn fetch_user(
        &self,
        auth_token: &str,
    ) -> std::result::Result<PlexUserProfile, PlexTvError> {
        if !is_valid_header_token(auth_token) {
            return Err(PlexTvError::Unauthorized(
                "Plex token contains invalid characters".to_string(),
            ));
        }
        let base = self.validated_base()?;
        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await
            .map_err(|e| PlexTvError::External(e.to_string()))?;

        let url = format!("{base}/api/v2/user");
        let res = self
            .resilience
            .send_with_retry("plex_tv", || {
                apply_plex_headers(
                    client.get(&url),
                    "application/json",
                    &self.client_identifier,
                    Some(auth_token),
                )
            })
            .await
            .map_err(|e| PlexTvError::External(format!("Plex user lookup failed: {e}")))?;

        if matches!(res.status(), StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            return Err(PlexTvError::Unauthorized(format!(
                "Plex user endpoint returned HTTP {}",
                res.status()
            )));
        }
        if !res.status().is_success() {
            return Err(PlexTvError::External(format!(
                "Plex user endpoint returned HTTP {}",
                res.status()
            )));
        }
        read_limited_json(res, SMALL_PLEX_RESPONSE_BYTES)
            .await
            .map_err(|e| PlexTvError::External(format!("Invalid Plex user JSON: {e}")))
    }

    /// Verifies that `auth_token` has access to at least one configured allowed Plex server
    /// (`GET /api/v2/resources?includeHttps=1&includeRelay=1&includeIPv6=1`).
    /// Fails closed when `require_server_access == true` and `raw_allowed_machine_ids` is empty.
    pub async fn verify_server_access(
        &self,
        auth_token: &str,
        require_server_access: bool,
        raw_allowed_machine_ids: &[String],
    ) -> std::result::Result<(), PlexTvError> {
        let allowed_machine_ids: Vec<&str> = raw_allowed_machine_ids
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();

        if !require_server_access && allowed_machine_ids.is_empty() {
            return Ok(());
        }
        if require_server_access && allowed_machine_ids.is_empty() {
            return Err(PlexTvError::Forbidden {
                reason: "no_allowed_servers_configured",
                message: "Plex server access verification requires at least one allowed Plex server to be configured in Auth Settings"
                    .to_string(),
            });
        }
        if !is_valid_header_token(auth_token) {
            return Err(PlexTvError::Unauthorized(
                "Plex token contains invalid characters".to_string(),
            ));
        }

        let base = self.validated_base()?;
        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await
            .map_err(|e| PlexTvError::External(e.to_string()))?;

        let resources_url = format!(
            "{base}/api/v2/resources?includeHttps=1&includeRelay=1&includeIPv6=1"
        );
        let rres = self
            .resilience
            .send_with_retry("plex_tv", || {
                apply_plex_headers(
                    client.get(&resources_url),
                    "application/json",
                    &self.client_identifier,
                    Some(auth_token),
                )
            })
            .await
            .map_err(|e| {
                PlexTvError::External(format!("Plex resources lookup failed: {e}"))
            })?;
        if !rres.status().is_success() {
            let status = rres.status();
            if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
                return Err(PlexTvError::External(format!(
                    "Unable to verify Plex server access due to upstream error (HTTP {status})"
                )));
            }
            if status == StatusCode::UNAUTHORIZED {
                return Err(PlexTvError::Unauthorized(format!(
                    "Plex token rejected while verifying server access (HTTP {status})"
                )));
            }
            return Err(PlexTvError::Forbidden {
                reason: "resources_lookup_failed",
                message: format!("Unable to verify Plex server access (HTTP {status})"),
            });
        }
        let resources: Vec<PlexResourceApi> = read_limited_json(rres, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| PlexTvError::External(format!("Invalid Plex resources JSON: {e}")))?;

        let server_ids: Vec<&str> = resources
            .iter()
            .filter(|r| {
                r.provides
                    .split(',')
                    .any(|p| p.trim().eq_ignore_ascii_case("server"))
            })
            .map(|r| r.client_identifier.trim())
            .filter(|s| !s.is_empty())
            .collect();

        let allowed = allowed_machine_ids.iter().any(|target| {
            server_ids
                .iter()
                .any(|sid| sid.eq_ignore_ascii_case(target))
        });
        if !allowed {
            return Err(PlexTvError::Forbidden {
                reason: "server_not_allowed",
                message: "Plex account does not have access to an allowed Plex server".to_string(),
            });
        }
        Ok(())
    }

    pub(super) async fn fetch_raw_resources(&self, auth_token: &str) -> Result<Vec<PlexResourceApi>> {
        if !is_valid_header_token(auth_token) {
            bail!("Plex token contains invalid characters");
        }
        let base = validate_base_url(&self.api_base_url, DEFAULT_PLEX_TV_BASE_URL)?;
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let resources_url = format!(
            "{base}/api/v2/resources?includeHttps=1&includeRelay=1&includeIPv6=1"
        );
        let res = self
            .resilience
            .send_with_retry("plex_tv", || {
                apply_plex_headers(
                    client.get(&resources_url),
                    "application/json",
                    &self.client_identifier,
                    Some(auth_token),
                )
            })
            .await
            .context("Failed to discover Plex servers")?;

        if !res.status().is_success() {
            bail!("Plex server discovery failed (HTTP {})", res.status());
        }

        read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .context("Invalid JSON from Plex resources")
    }
}
