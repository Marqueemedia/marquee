//! HTTP client for Marquee's unified Metadata Relay OAuth Broker (`/oauth/*`).
//!
//! Owns [`RelayOAuthClient`] for discovery, device/PIN/`request_token`, and callback+poll flows.
//! DTOs live in `relay_oauth::types`. Does *not* own DB persistence or syncing (`marquee-core`).
//! Invariants: pooled `get_or_build_no_redirects`, SSRF-checked HTTPS authorize URLs, never retries
//! rotating refresh calls, and redacts all secrets on errors.

mod types;

use std::fmt;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;

use crate::http::{
    HttpClientFactory, SMALL_MAX_RESPONSE_BYTES, read_limited_bytes, redact_secrets_in_text,
    redact_url_secrets, reject_cloud_metadata_url, reject_url_credentials, validate_base_url,
};
use crate::metadata::{TraktDeviceCode, TraktDevicePollResult, TraktOAuthToken};
use crate::resilience::{ClassifiedHttpError, HttpResilience};

pub use types::{
    RelayCallbackStart, RelayMdbListDeviceStart, RelayOAuthPollResult, RelayOAuthProviders,
    RelayOAuthToken, RelaySimklPinStart, RelaySimklPollResult, RelayTmdbPollResult, RelayTmdbStart,
    RelayTraktPkcePollResult,
};

const RELAY_OAUTH_TIMEOUT: Duration = Duration::from_secs(15);
const RELAY_OAUTH_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);

/// Client for Marquee's unified Metadata Relay OAuth Broker (`/oauth/*`).
#[derive(Clone)]
pub struct RelayOAuthClient {
    http: HttpClientFactory,
    resilience: HttpResilience,
    base_url: String,
    bearer_token: Option<SecretString>,
}

impl fmt::Debug for RelayOAuthClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayOAuthClient")
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("has_bearer_token", &self.bearer_token.is_some())
            .finish()
    }
}

fn validate_relay_user_url(raw: &str, label: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || trimmed.chars().any(char::is_control) {
        bail!("Relay {label} URL is empty or invalid");
    }
    let parsed = url::Url::parse(trimmed).with_context(|| format!("Invalid relay {label} URL"))?;
    if parsed.scheme() != "https" {
        bail!("Relay {label} URL must use https://");
    }
    reject_url_credentials(&parsed)?;
    reject_cloud_metadata_url(trimmed)?;
    Ok(trimmed.to_string())
}

fn require_non_blank(raw: &str, field: &str, label: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("Relay {label} response missing {field}");
    }
    Ok(trimmed.to_string())
}

impl RelayOAuthClient {
    /// Creates a new relay OAuth broker client after SSRF-validating `relay_base_url`.
    pub fn new(
        http: HttpClientFactory,
        relay_base_url: &str,
        bearer_token: Option<SecretString>,
    ) -> Result<Self> {
        let clean = validate_base_url(relay_base_url, "https://metadata.getmarquee.org")?;
        let trimmed_token = bearer_token.filter(|t| !t.expose_secret().trim().is_empty());
        Ok(Self {
            http,
            resilience: HttpResilience::new(),
            base_url: clean.trim_end_matches('/').to_string(),
            bearer_token: trimmed_token,
        })
    }

    pub fn with_resilience(mut self, resilience: HttpResilience) -> Self {
        self.resilience = resilience;
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    fn apply_auth(&self, req: reqwest::RequestBuilder, timeout: Duration) -> reqwest::RequestBuilder {
        let req = req
            .header(reqwest::header::ACCEPT, "application/json")
            .timeout(timeout);
        if let Some(ref tok) = self.bearer_token {
            req.bearer_auth(tok.expose_secret().trim())
        } else {
            req
        }
    }

    async fn post_json_bytes(
        &self,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<(StatusCode, Vec<u8>)> {
        self.resilience.acquire_rate_limit("relay:oauth", 5).await;
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let url = format!("{}{}", self.base_url, path);
        let mut req = self.apply_auth(client.post(&url), RELAY_OAUTH_TIMEOUT);
        if let Some(b) = body {
            req = req.json(b);
        } else {
            req = req
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body("{}");
        }
        let res = req.send().await.map_err(|e| {
            let clean = e.without_url();
            anyhow::anyhow!(
                "Relay OAuth request to {path} failed: {}",
                redact_secrets_in_text(&clean.to_string())
            )
        })?;
        let status = res.status();
        let bytes = read_limited_bytes(res, SMALL_MAX_RESPONSE_BYTES).await?;
        Ok((status, bytes))
    }

    fn map_error_status(path: &str, status: StatusCode, bytes: &[u8]) -> anyhow::Error {
        let err_code = serde_json::from_slice::<serde_json::Value>(bytes)
            .ok()
            .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string));
        let msg = match (status, err_code.as_deref()) {
            (StatusCode::SERVICE_UNAVAILABLE, Some("provider_not_configured")) => {
                "OAuth provider is not configured on the metadata relay".to_string()
            }
            (StatusCode::TOO_MANY_REQUESTS, _) => {
                "Metadata relay OAuth rate limit exceeded; please retry shortly".to_string()
            }
            (StatusCode::FORBIDDEN, Some("invalid_poll_secret")) => {
                "Invalid OAuth poll secret".to_string()
            }
            (StatusCode::UNAUTHORIZED, Some("refresh_failed")) => {
                "OAuth refresh token was rejected or revoked (please reconnect)".to_string()
            }
            _ => format!(
                "Metadata relay OAuth endpoint {path} returned HTTP {}",
                status.as_u16()
            ),
        };
        anyhow::Error::new(ClassifiedHttpError::from_status_and_retry(status, None, msg))
    }

    /// Queries `GET /oauth/providers` to discover which OAuth providers are enabled on the relay.
    pub async fn fetch_providers(&self) -> Result<RelayOAuthProviders> {
        self.resilience.acquire_rate_limit("relay:oauth", 5).await;
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let url = format!("{}/oauth/providers", self.base_url);
        let res = self
            .apply_auth(client.get(&url), RELAY_OAUTH_DISCOVERY_TIMEOUT)
            .send()
            .await
            .map_err(|e| {
                anyhow::anyhow!(
                    "Relay OAuth provider discovery failed: {}",
                    redact_secrets_in_text(&e.without_url().to_string())
                )
            })?;
        let status = res.status();
        let bytes = read_limited_bytes(res, SMALL_MAX_RESPONSE_BYTES).await?;
        if !status.is_success() {
            return Err(Self::map_error_status("/oauth/providers", status, &bytes));
        }
        serde_json::from_slice(&bytes).context("Failed to parse relay /oauth/providers response")
    }

    // ── Trakt ─────────────────────────────────────────────────────────────

    pub async fn trakt_start_pkce(&self) -> Result<RelayCallbackStart> {
        let (status, bytes) = self.post_json_bytes("/oauth/trakt/start", None).await?;
        if !status.is_success() {
            return Err(Self::map_error_status("/oauth/trakt/start", status, &bytes));
        }
        #[derive(Deserialize)]
        struct Raw {
            state: String,
            poll_secret: String,
            authorize_url: String,
            #[serde(default = "default_expires")]
            expires_in: u64,
            #[serde(default = "default_interval")]
            interval: u64,
        }
        let raw: Raw =
            serde_json::from_slice(&bytes).context("Invalid relay Trakt PKCE start response")?;
        let state = require_non_blank(&raw.state, "state", "Trakt PKCE start")?;
        let poll_secret = require_non_blank(&raw.poll_secret, "poll_secret", "Trakt PKCE start")?;
        let authorize_url = validate_relay_user_url(&raw.authorize_url, "Trakt authorize")?;
        Ok(RelayCallbackStart {
            state,
            poll_secret: SecretString::from(poll_secret),
            authorize_url,
            expires_in: raw.expires_in.clamp(60, 1800),
            interval: raw.interval.clamp(2, 30),
        })
    }

    pub async fn trakt_poll_pkce(
        &self,
        state: &str,
        poll_secret: &str,
    ) -> Result<RelayTraktPkcePollResult> {
        let payload = serde_json::json!({
            "state": state.trim(),
            "poll_secret": poll_secret.trim(),
        });
        let (status, bytes) = self
            .post_json_bytes("/oauth/trakt/poll", Some(&payload))
            .await?;
        if !status.is_success() {
            return Err(Self::map_error_status("/oauth/trakt/poll", status, &bytes));
        }
        #[derive(Deserialize)]
        struct Raw {
            status: String,
            #[serde(default)]
            access_token: Option<String>,
            #[serde(default)]
            refresh_token: Option<String>,
            #[serde(default)]
            expires_in: Option<i64>,
            #[serde(default)]
            created_at: Option<i64>,
            #[serde(default)]
            client_id: Option<String>,
        }
        let raw: Raw =
            serde_json::from_slice(&bytes).context("Invalid relay Trakt PKCE poll response")?;
        match raw.status.as_str() {
            "authorized" => {
                let access = raw
                    .access_token
                    .filter(|s| !s.trim().is_empty())
                    .context("Relay Trakt PKCE authorized response missing access_token")?;
                let refresh = raw
                    .refresh_token
                    .filter(|s| !s.trim().is_empty())
                    .context("Relay Trakt PKCE authorized response missing refresh_token")?;
                let client_id = raw
                    .client_id
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                Ok(RelayTraktPkcePollResult::Authorized {
                    token: TraktOAuthToken {
                        access_token: access,
                        refresh_token: refresh,
                        expires_in: raw.expires_in.unwrap_or(86_400),
                        created_at: raw
                            .created_at
                            .unwrap_or_else(|| chrono::Utc::now().timestamp()),
                    },
                    client_id,
                })
            }
            "pending" => Ok(RelayTraktPkcePollResult::Pending),
            "denied" => Ok(RelayTraktPkcePollResult::Denied),
            "expired" => Ok(RelayTraktPkcePollResult::Expired),
            other => bail!("Unexpected relay Trakt PKCE poll status '{other}'"),
        }
    }

    pub async fn trakt_start_device(&self) -> Result<TraktDeviceCode> {
        let (status, bytes) = self.post_json_bytes("/oauth/trakt/device/code", None).await?;
        if !status.is_success() {
            return Err(Self::map_error_status(
                "/oauth/trakt/device/code",
                status,
                &bytes,
            ));
        }
        #[derive(Deserialize)]
        struct Raw {
            device_code: String,
            user_code: String,
            verification_url: String,
            #[serde(default = "default_expires")]
            expires_in: u64,
            #[serde(default = "default_interval")]
            interval: u64,
        }
        let raw: Raw =
            serde_json::from_slice(&bytes).context("Invalid relay Trakt device code response")?;
        let device_code =
            require_non_blank(&raw.device_code, "device_code", "Trakt device start")?;
        let user_code = require_non_blank(&raw.user_code, "user_code", "Trakt device start")?;
        let verification_url =
            validate_relay_user_url(&raw.verification_url, "Trakt verification")?;
        Ok(TraktDeviceCode {
            device_code,
            user_code,
            verification_url,
            expires_in: raw.expires_in.clamp(60, 3600),
            interval: raw.interval.clamp(2, 30),
        })
    }

    pub async fn trakt_poll_device(&self, device_code: &str) -> Result<TraktDevicePollResult> {
        let payload = serde_json::json!({ "device_code": device_code.trim() });
        let (status, bytes) = self
            .post_json_bytes("/oauth/trakt/device/token", Some(&payload))
            .await?;
        if !status.is_success() {
            return Err(Self::map_error_status(
                "/oauth/trakt/device/token",
                status,
                &bytes,
            ));
        }
        #[derive(Deserialize)]
        struct Raw {
            status: String,
            #[serde(default)]
            access_token: Option<String>,
            #[serde(default)]
            refresh_token: Option<String>,
            #[serde(default)]
            expires_in: Option<i64>,
            #[serde(default)]
            created_at: Option<i64>,
            #[serde(default)]
            upstream_status: Option<u16>,
        }
        let raw: Raw =
            serde_json::from_slice(&bytes).context("Invalid relay Trakt device poll response")?;
        match raw.status.as_str() {
            "authorized" => {
                let access = raw
                    .access_token
                    .filter(|s| !s.trim().is_empty())
                    .context("Relay Trakt authorized response missing access_token")?;
                let refresh = raw
                    .refresh_token
                    .filter(|s| !s.trim().is_empty())
                    .context("Relay Trakt authorized response missing refresh_token")?;
                Ok(TraktDevicePollResult::Authorized(TraktOAuthToken {
                    access_token: access,
                    refresh_token: refresh,
                    expires_in: raw.expires_in.unwrap_or(86_400),
                    created_at: raw
                        .created_at
                        .unwrap_or_else(|| chrono::Utc::now().timestamp()),
                }))
            }
            "pending" => Ok(TraktDevicePollResult::Pending),
            "slow_down" => Ok(TraktDevicePollResult::SlowDown),
            "denied_or_expired" => match raw.upstream_status {
                Some(404) => Ok(TraktDevicePollResult::NotFound),
                Some(409) => Ok(TraktDevicePollResult::AlreadyUsed),
                Some(418) => Ok(TraktDevicePollResult::Denied),
                _ => Ok(TraktDevicePollResult::Expired),
            },
            other => bail!("Unexpected relay Trakt poll status '{other}'"),
        }
    }

    pub async fn trakt_refresh(&self, refresh_token: &str) -> Result<TraktOAuthToken> {
        let payload = serde_json::json!({ "refresh_token": refresh_token.trim() });
        let (status, bytes) = self
            .post_json_bytes("/oauth/trakt/refresh", Some(&payload))
            .await?;
        if !status.is_success() {
            return Err(Self::map_error_status(
                "/oauth/trakt/refresh",
                status,
                &bytes,
            ));
        }
        #[derive(Deserialize)]
        struct Raw {
            access_token: String,
            refresh_token: String,
            #[serde(default)]
            expires_in: Option<i64>,
            #[serde(default)]
            created_at: Option<i64>,
        }
        let raw: Raw =
            serde_json::from_slice(&bytes).context("Invalid relay Trakt refresh response")?;
        let access_token =
            require_non_blank(&raw.access_token, "access_token", "Trakt refresh")?;
        let refresh_token =
            require_non_blank(&raw.refresh_token, "refresh_token", "Trakt refresh")?;
        Ok(TraktOAuthToken {
            access_token,
            refresh_token,
            expires_in: raw.expires_in.unwrap_or(86_400),
            created_at: raw
                .created_at
                .unwrap_or_else(|| chrono::Utc::now().timestamp()),
        })
    }

    // ── TMDB v4 ───────────────────────────────────────────────────────────

    pub async fn tmdb_start(&self) -> Result<RelayTmdbStart> {
        let (status, bytes) = self.post_json_bytes("/oauth/tmdb/start", None).await?;
        if !status.is_success() {
            return Err(Self::map_error_status("/oauth/tmdb/start", status, &bytes));
        }
        #[derive(Deserialize)]
        struct Raw {
            request_token: String,
            authorize_url: String,
            #[serde(default = "default_expires")]
            expires_in: u64,
            #[serde(default = "default_interval")]
            interval: u64,
        }
        let raw: Raw =
            serde_json::from_slice(&bytes).context("Invalid relay TMDB v4 start response")?;
        let request_token =
            require_non_blank(&raw.request_token, "request_token", "TMDB v4 start")?;
        let authorize_url = validate_relay_user_url(&raw.authorize_url, "TMDB authorize")?;
        Ok(RelayTmdbStart {
            request_token: SecretString::from(request_token),
            authorize_url,
            expires_in: raw.expires_in.clamp(60, 1800),
            interval: raw.interval.clamp(2, 30),
        })
    }

    pub async fn tmdb_poll(&self, request_token: &str) -> Result<RelayTmdbPollResult> {
        let payload = serde_json::json!({ "request_token": request_token.trim() });
        let (status, bytes) = self
            .post_json_bytes("/oauth/tmdb/poll", Some(&payload))
            .await?;
        if !status.is_success() {
            return Err(Self::map_error_status("/oauth/tmdb/poll", status, &bytes));
        }
        #[derive(Deserialize)]
        struct Raw {
            status: String,
            #[serde(default)]
            access_token: Option<String>,
            #[serde(default)]
            account_id: Option<String>,
        }
        let raw: Raw =
            serde_json::from_slice(&bytes).context("Invalid relay TMDB v4 poll response")?;
        match raw.status.as_str() {
            "authorized" => {
                let access_token = raw
                    .access_token
                    .filter(|s| !s.trim().is_empty())
                    .context("Relay TMDB v4 authorized response missing access_token")?;
                let account_id = raw
                    .account_id
                    .filter(|s| !s.trim().is_empty())
                    .context("Relay TMDB v4 authorized response missing account_id")?;
                Ok(RelayTmdbPollResult::Authorized {
                    access_token: SecretString::from(access_token),
                    account_id,
                })
            }
            "pending" => Ok(RelayTmdbPollResult::Pending),
            "expired" => Ok(RelayTmdbPollResult::Expired),
            other => bail!("Unexpected relay TMDB v4 poll status '{other}'"),
        }
    }

    // ── Simkl ─────────────────────────────────────────────────────────────

    pub async fn simkl_start_pin(&self) -> Result<RelaySimklPinStart> {
        let (status, bytes) = self.post_json_bytes("/oauth/simkl/pin/start", None).await?;
        if !status.is_success() {
            return Err(Self::map_error_status(
                "/oauth/simkl/pin/start",
                status,
                &bytes,
            ));
        }
        #[derive(Deserialize)]
        struct Raw {
            user_code: String,
            verification_url: String,
            #[serde(default = "default_expires")]
            expires_in: u64,
            #[serde(default = "default_interval")]
            interval: u64,
        }
        let raw: Raw =
            serde_json::from_slice(&bytes).context("Invalid relay Simkl PIN start response")?;
        let user_code = require_non_blank(&raw.user_code, "user_code", "Simkl PIN start")?;
        let verification_url =
            validate_relay_user_url(&raw.verification_url, "Simkl verification")?;
        Ok(RelaySimklPinStart {
            user_code,
            verification_url,
            expires_in: raw.expires_in.clamp(60, 1800),
            interval: raw.interval.clamp(2, 30),
        })
    }

    pub async fn simkl_poll_pin(&self, user_code: &str) -> Result<RelaySimklPollResult> {
        let payload = serde_json::json!({ "user_code": user_code.trim() });
        let (status, bytes) = self
            .post_json_bytes("/oauth/simkl/pin/poll", Some(&payload))
            .await?;
        if !status.is_success() {
            return Err(Self::map_error_status(
                "/oauth/simkl/pin/poll",
                status,
                &bytes,
            ));
        }
        #[derive(Deserialize)]
        struct Raw {
            status: String,
            #[serde(default)]
            access_token: Option<String>,
            #[serde(default)]
            client_id: Option<String>,
        }
        let raw: Raw =
            serde_json::from_slice(&bytes).context("Invalid relay Simkl PIN poll response")?;
        match raw.status.as_str() {
            "authorized" => {
                let tok = raw
                    .access_token
                    .filter(|s| !s.trim().is_empty())
                    .context("Relay Simkl authorized response missing access_token")?;
                let client_id = raw
                    .client_id
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                Ok(RelaySimklPollResult::Authorized {
                    access_token: SecretString::from(tok),
                    client_id,
                })
            }
            "pending" => Ok(RelaySimklPollResult::Pending),
            "expired" => Ok(RelaySimklPollResult::Expired),
            other => bail!("Unexpected relay Simkl poll status '{other}'"),
        }
    }

    // ── MDBList ───────────────────────────────────────────────────────────

    pub async fn mdblist_start_device(&self) -> Result<RelayMdbListDeviceStart> {
        let (status, bytes) = self
            .post_json_bytes("/oauth/mdblist/device/code", None)
            .await?;
        if !status.is_success() {
            return Err(Self::map_error_status(
                "/oauth/mdblist/device/code",
                status,
                &bytes,
            ));
        }
        #[derive(Deserialize)]
        struct Raw {
            device_code: String,
            user_code: String,
            verification_uri: String,
            #[serde(default)]
            verification_uri_complete: Option<String>,
            #[serde(default = "default_expires")]
            expires_in: u64,
            #[serde(default = "default_interval")]
            interval: u64,
        }
        let raw: Raw =
            serde_json::from_slice(&bytes).context("Invalid relay MDBList device start response")?;
        let device_code =
            require_non_blank(&raw.device_code, "device_code", "MDBList device start")?;
        let user_code = require_non_blank(&raw.user_code, "user_code", "MDBList device start")?;
        let verification_uri =
            validate_relay_user_url(&raw.verification_uri, "MDBList verification")?;
        let verification_uri_complete = raw
            .verification_uri_complete
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| validate_relay_user_url(s, "MDBList verification_uri_complete"))
            .transpose()?;
        Ok(RelayMdbListDeviceStart {
            device_code: SecretString::from(device_code),
            user_code,
            verification_uri,
            verification_uri_complete,
            expires_in: raw.expires_in.clamp(60, 1800),
            interval: raw.interval.clamp(2, 30),
        })
    }

    pub async fn mdblist_poll_device(&self, device_code: &str) -> Result<RelayOAuthPollResult> {
        let payload = serde_json::json!({ "device_code": device_code.trim() });
        let (status, bytes) = self
            .post_json_bytes("/oauth/mdblist/device/token", Some(&payload))
            .await?;
        if !status.is_success() {
            return Err(Self::map_error_status(
                "/oauth/mdblist/device/token",
                status,
                &bytes,
            ));
        }
        parse_generic_poll_response(&bytes, "MDBList")
    }

    pub async fn mdblist_refresh(&self, refresh_token: &str) -> Result<RelayOAuthToken> {
        let payload = serde_json::json!({ "refresh_token": refresh_token.trim() });
        let (status, bytes) = self
            .post_json_bytes("/oauth/mdblist/refresh", Some(&payload))
            .await?;
        if !status.is_success() {
            return Err(Self::map_error_status(
                "/oauth/mdblist/refresh",
                status,
                &bytes,
            ));
        }
        parse_generic_token_response(&bytes, "MDBList")
    }

    // ── AniList & MyAnimeList (Callback + Atomic One-Time Poll) ──────────

    pub async fn callback_start(&self, provider: &str) -> Result<RelayCallbackStart> {
        if !matches!(provider, "anilist" | "mal") {
            bail!("Unsupported relay callback OAuth provider '{provider}'");
        }
        let path = format!("/oauth/{provider}/start");
        let (status, bytes) = self.post_json_bytes(&path, None).await?;
        if !status.is_success() {
            return Err(Self::map_error_status(&path, status, &bytes));
        }
        #[derive(Deserialize)]
        struct Raw {
            state: String,
            poll_secret: String,
            authorize_url: String,
            #[serde(default = "default_callback_expires")]
            expires_in: u64,
            #[serde(default = "default_interval")]
            interval: u64,
        }
        let raw: Raw = serde_json::from_slice(&bytes)
            .with_context(|| format!("Invalid relay {provider} OAuth start response"))?;
        let state = require_non_blank(&raw.state, "state", provider)?;
        let poll_secret = require_non_blank(&raw.poll_secret, "poll_secret", provider)?;
        let authorize_url = validate_relay_user_url(&raw.authorize_url, &format!("{provider} authorize"))?;
        Ok(RelayCallbackStart {
            state,
            poll_secret: SecretString::from(poll_secret),
            authorize_url,
            expires_in: raw.expires_in.clamp(60, 900),
            interval: raw.interval.clamp(2, 30),
        })
    }

    pub async fn callback_poll(
        &self,
        provider: &str,
        state: &str,
        poll_secret: &str,
    ) -> Result<RelayOAuthPollResult> {
        if !matches!(provider, "anilist" | "mal") {
            bail!("Unsupported relay callback OAuth provider '{provider}'");
        }
        let path = format!("/oauth/{provider}/poll");
        let payload = serde_json::json!({
            "state": state.trim(),
            "poll_secret": poll_secret.trim(),
        });
        let (status, bytes) = self.post_json_bytes(&path, Some(&payload)).await?;
        if !status.is_success() {
            return Err(Self::map_error_status(&path, status, &bytes));
        }
        parse_generic_poll_response(&bytes, provider)
    }

    pub async fn mal_refresh(&self, refresh_token: &str) -> Result<RelayOAuthToken> {
        let payload = serde_json::json!({ "refresh_token": refresh_token.trim() });
        let (status, bytes) = self
            .post_json_bytes("/oauth/mal/refresh", Some(&payload))
            .await?;
        if !status.is_success() {
            return Err(Self::map_error_status(
                "/oauth/mal/refresh",
                status,
                &bytes,
            ));
        }
        parse_generic_token_response(&bytes, "MyAnimeList")
    }
}

fn default_expires() -> u64 {
    600
}

fn default_callback_expires() -> u64 {
    300
}

fn default_interval() -> u64 {
    3
}

fn parse_generic_poll_response(bytes: &[u8], label: &str) -> Result<RelayOAuthPollResult> {
    #[derive(Deserialize)]
    struct Raw {
        status: String,
        #[serde(default)]
        access_token: Option<String>,
        #[serde(default)]
        refresh_token: Option<String>,
        #[serde(default)]
        expires_in: Option<i64>,
        #[serde(default)]
        token_type: Option<String>,
    }
    let raw: Raw = serde_json::from_slice(bytes)
        .with_context(|| format!("Invalid relay {label} poll response"))?;
    match raw.status.as_str() {
        "authorized" => {
            let access = raw
                .access_token
                .filter(|s| !s.trim().is_empty())
                .with_context(|| format!("Relay {label} authorized response missing access_token"))?;
            Ok(RelayOAuthPollResult::Authorized(RelayOAuthToken {
                access_token: SecretString::from(access),
                refresh_token: raw
                    .refresh_token
                    .filter(|s| !s.trim().is_empty())
                    .map(SecretString::from),
                expires_in: raw.expires_in,
                token_type: raw.token_type,
            }))
        }
        "pending" => Ok(RelayOAuthPollResult::Pending),
        "slow_down" => Ok(RelayOAuthPollResult::SlowDown),
        "denied" => Ok(RelayOAuthPollResult::Denied),
        "expired" | "denied_or_expired" => Ok(RelayOAuthPollResult::Expired),
        other => bail!("Unexpected relay {label} poll status '{other}'"),
    }
}

fn parse_generic_token_response(bytes: &[u8], label: &str) -> Result<RelayOAuthToken> {
    #[derive(Deserialize)]
    struct Raw {
        access_token: String,
        #[serde(default)]
        refresh_token: Option<String>,
        #[serde(default)]
        expires_in: Option<i64>,
        #[serde(default)]
        token_type: Option<String>,
    }
    let raw: Raw = serde_json::from_slice(bytes)
        .with_context(|| format!("Invalid relay {label} token response"))?;
    let access_token = require_non_blank(&raw.access_token, "access_token", label)?;
    let refresh_token = raw
        .refresh_token
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(SecretString::from);
    Ok(RelayOAuthToken {
        access_token: SecretString::from(access_token),
        refresh_token,
        expires_in: raw.expires_in,
        token_type: raw.token_type,
    })
}

#[cfg(test)]
mod tests;
