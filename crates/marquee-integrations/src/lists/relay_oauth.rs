//! HTTP client for Marquee's unified Metadata Relay OAuth Broker (`/oauth/*`).
//!
//! Owns [`RelayOAuthClient`] and typed DTOs for relay capability discovery (`GET /oauth/providers`),
//! stateless Device Code / PIN / `request_token` flows (Trakt, TMDB v4, Simkl, MDBList), and
//! short-TTL Callback + atomic one-time Poll flows (AniList, MyAnimeList).
//! Does *not* own DB persistence, token encryption, or list syncing (`marquee-core::import_lists`).
//!
//! # Security Invariants
//! - Uses pooled `HttpClientFactory::get_or_build_no_redirects(false, None)` and `validate_base_url`.
//! - Wraps all returned tokens and `poll_secret` values in `SecretString` with redacted `Debug`.
//! - Never auto-retries rotating refresh-token calls (`trakt_refresh`, `mdblist_refresh`,
//!   `mal_refresh`) — paces via `HttpResilience::acquire_rate_limit` only.
//! - Redacts all secrets and URLs on every error path.

use std::fmt;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::http::{
    HttpClientFactory, SMALL_MAX_RESPONSE_BYTES, read_limited_bytes, redact_secrets_in_text,
    redact_url_secrets, validate_base_url,
};
use crate::metadata::{TraktDeviceCode, TraktDevicePollResult, TraktOAuthToken};
use crate::resilience::HttpResilience;

const RELAY_OAUTH_TIMEOUT: Duration = Duration::from_secs(15);

/// Capability flags returned by `GET {relay}/oauth/providers`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RelayOAuthProviders {
    #[serde(default)]
    pub trakt: bool,
    #[serde(default)]
    pub tmdb: bool,
    #[serde(default)]
    pub simkl: bool,
    #[serde(default)]
    pub anilist: bool,
    #[serde(default)]
    pub mal: bool,
    #[serde(default)]
    pub mdblist: bool,
}

/// Generic OAuth token bundle returned by relay poll/refresh endpoints.
#[derive(Clone)]
pub struct RelayOAuthToken {
    pub access_token: SecretString,
    pub refresh_token: Option<SecretString>,
    pub expires_in: Option<i64>,
    pub token_type: Option<String>,
}

impl fmt::Debug for RelayOAuthToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayOAuthToken")
            .field("access_token", &"[REDACTED]")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("expires_in", &self.expires_in)
            .field("token_type", &self.token_type)
            .finish()
    }
}

/// Start response for `POST /oauth/tmdb/start`.
#[derive(Clone)]
pub struct RelayTmdbStart {
    pub request_token: SecretString,
    pub authorize_url: String,
    pub expires_in: u64,
    pub interval: u64,
}

impl fmt::Debug for RelayTmdbStart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayTmdbStart")
            .field("request_token", &"[REDACTED]")
            .field("authorize_url", &redact_url_secrets(&self.authorize_url))
            .field("expires_in", &self.expires_in)
            .field("interval", &self.interval)
            .finish()
    }
}

/// Poll outcome for `POST /oauth/tmdb/poll`.
#[derive(Clone)]
pub enum RelayTmdbPollResult {
    Pending,
    Expired,
    Authorized {
        access_token: SecretString,
        account_id: String,
    },
}

impl fmt::Debug for RelayTmdbPollResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pending => f.write_str("RelayTmdbPollResult::Pending"),
            Self::Expired => f.write_str("RelayTmdbPollResult::Expired"),
            Self::Authorized { account_id, .. } => f
                .debug_struct("RelayTmdbPollResult::Authorized")
                .field("access_token", &"[REDACTED]")
                .field("account_id", account_id)
                .finish(),
        }
    }
}

/// Start response for `POST /oauth/simkl/pin/start`.
#[derive(Debug, Clone)]
pub struct RelaySimklPinStart {
    pub user_code: String,
    pub verification_url: String,
    pub expires_in: u64,
    pub interval: u64,
}

/// Poll outcome for `POST /oauth/simkl/pin/poll`.
#[derive(Clone)]
pub enum RelaySimklPollResult {
    Pending,
    Expired,
    Authorized { access_token: SecretString },
}

impl fmt::Debug for RelaySimklPollResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pending => f.write_str("RelaySimklPollResult::Pending"),
            Self::Expired => f.write_str("RelaySimklPollResult::Expired"),
            Self::Authorized { .. } => f.write_str("RelaySimklPollResult::Authorized([REDACTED])"),
        }
    }
}

/// Start response for `POST /oauth/mdblist/device/code`.
#[derive(Clone)]
pub struct RelayMdbListDeviceStart {
    pub device_code: SecretString,
    pub user_code: String,
    pub verification_uri: String,
    pub verification_uri_complete: Option<String>,
    pub expires_in: u64,
    pub interval: u64,
}

impl fmt::Debug for RelayMdbListDeviceStart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayMdbListDeviceStart")
            .field("device_code", &"[REDACTED]")
            .field("user_code", &self.user_code)
            .field("verification_uri", &self.verification_uri)
            .field("expires_in", &self.expires_in)
            .field("interval", &self.interval)
            .finish()
    }
}

/// Start response for `POST /oauth/{anilist,mal}/start`.
#[derive(Clone)]
pub struct RelayCallbackStart {
    pub state: String,
    pub poll_secret: SecretString,
    pub authorize_url: String,
    pub expires_in: u64,
    pub interval: u64,
}

impl fmt::Debug for RelayCallbackStart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayCallbackStart")
            .field("state", &"[REDACTED]")
            .field("poll_secret", &"[REDACTED]")
            .field("authorize_url", &redact_url_secrets(&self.authorize_url))
            .field("expires_in", &self.expires_in)
            .field("interval", &self.interval)
            .finish()
    }
}

/// Normalized poll outcome for MDBList, AniList, and MyAnimeList.
#[derive(Debug, Clone)]
pub enum RelayOAuthPollResult {
    Pending,
    SlowDown,
    Denied,
    Expired,
    Authorized(RelayOAuthToken),
}

/// Poll outcome for Trakt PKCE (`POST /oauth/trakt/poll`).
#[derive(Clone)]
pub enum RelayTraktPkcePollResult {
    Pending,
    Denied,
    Expired,
    Authorized {
        token: TraktOAuthToken,
        client_id: Option<String>,
    },
}

impl fmt::Debug for RelayTraktPkcePollResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pending => f.write_str("RelayTraktPkcePollResult::Pending"),
            Self::Denied => f.write_str("RelayTraktPkcePollResult::Denied"),
            Self::Expired => f.write_str("RelayTraktPkcePollResult::Expired"),
            Self::Authorized { client_id, .. } => f
                .debug_struct("RelayTraktPkcePollResult::Authorized")
                .field("token", &"[REDACTED]")
                .field("client_id", &client_id.as_ref().map(|_| "[SET]"))
                .finish(),
        }
    }
}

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

    fn apply_auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let req = req
            .header(reqwest::header::ACCEPT, "application/json")
            .timeout(RELAY_OAUTH_TIMEOUT);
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
        let mut req = self.apply_auth(client.post(&url));
        if let Some(b) = body {
            req = req.json(b);
        } else {
            req = req
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body("{}");
        }
        let res = req.send().await.map_err(|e| {
            anyhow::anyhow!(
                "Relay OAuth request to {path} failed: {}",
                redact_secrets_in_text(&e.without_url().to_string())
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
        match (status, err_code.as_deref()) {
            (StatusCode::SERVICE_UNAVAILABLE, Some("provider_not_configured")) => {
                anyhow::anyhow!("OAuth provider is not configured on the metadata relay")
            }
            (StatusCode::TOO_MANY_REQUESTS, _) => {
                anyhow::anyhow!("Metadata relay OAuth rate limit exceeded; please retry shortly")
            }
            (StatusCode::FORBIDDEN, Some("invalid_poll_secret")) => {
                anyhow::anyhow!("Invalid OAuth poll secret")
            }
            (StatusCode::UNAUTHORIZED, Some("refresh_failed")) => {
                anyhow::anyhow!("OAuth refresh token was rejected or revoked (please reconnect)")
            }
            _ => anyhow::anyhow!(
                "Metadata relay OAuth endpoint {path} returned HTTP {}",
                status.as_u16()
            ),
        }
    }

    /// Queries `GET /oauth/providers` to discover which OAuth providers are enabled on the relay.
    pub async fn fetch_providers(&self) -> Result<RelayOAuthProviders> {
        self.resilience.acquire_rate_limit("relay:oauth", 5).await;
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let url = format!("{}/oauth/providers", self.base_url);
        let res = self
            .apply_auth(client.get(&url))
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
        if raw.state.trim().is_empty() || raw.poll_secret.trim().is_empty() {
            bail!("Relay Trakt PKCE start response missing state or poll_secret");
        }
        Ok(RelayCallbackStart {
            state: raw.state,
            poll_secret: SecretString::from(raw.poll_secret),
            authorize_url: raw.authorize_url,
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
        Ok(TraktDeviceCode {
            device_code: raw.device_code,
            user_code: raw.user_code,
            verification_url: raw.verification_url,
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
        Ok(TraktOAuthToken {
            access_token: raw.access_token,
            refresh_token: raw.refresh_token,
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
        Ok(RelayTmdbStart {
            request_token: SecretString::from(raw.request_token),
            authorize_url: raw.authorize_url,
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
        Ok(RelaySimklPinStart {
            user_code: raw.user_code,
            verification_url: raw.verification_url,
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
        }
        let raw: Raw =
            serde_json::from_slice(&bytes).context("Invalid relay Simkl PIN poll response")?;
        match raw.status.as_str() {
            "authorized" => {
                let tok = raw
                    .access_token
                    .filter(|s| !s.trim().is_empty())
                    .context("Relay Simkl authorized response missing access_token")?;
                Ok(RelaySimklPollResult::Authorized {
                    access_token: SecretString::from(tok),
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
        Ok(RelayMdbListDeviceStart {
            device_code: SecretString::from(raw.device_code),
            user_code: raw.user_code,
            verification_uri: raw.verification_uri,
            verification_uri_complete: raw.verification_uri_complete,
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
        Ok(RelayCallbackStart {
            state: raw.state,
            poll_secret: SecretString::from(raw.poll_secret),
            authorize_url: raw.authorize_url,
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
        "denied" | "denied_or_expired" => Ok(RelayOAuthPollResult::Denied),
        "expired" => Ok(RelayOAuthPollResult::Expired),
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
    Ok(RelayOAuthToken {
        access_token: SecretString::from(raw.access_token),
        refresh_token: raw
            .refresh_token
            .filter(|s| !s.trim().is_empty())
            .map(SecretString::from),
        expires_in: raw.expires_in,
        token_type: raw.token_type,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{body_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn relay_oauth_client_covers_discovery_device_pin_tmdb_callback_and_redaction() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/oauth/providers"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "trakt": true,
                "tmdb": true,
                "simkl": true,
                "anilist": true,
                "mal": true,
                "mdblist": false
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/oauth/tmdb/start"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "request_token": "req-tok-secret",
                "authorize_url": "https://www.themoviedb.org/auth/access?request_token=req-tok-secret",
                "expires_in": 900,
                "interval": 3
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/oauth/tmdb/poll"))
            .and(body_json(json!({ "request_token": "req-tok-secret" })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "status": "authorized",
                "access_token": "tmdb-v4-super-secret",
                "account_id": "acct-42"
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/oauth/simkl/pin/start"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "user_code": "AB12C",
                "verification_url": "https://simkl.com/pin",
                "expires_in": 900,
                "interval": 5
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/oauth/simkl/pin/poll"))
            .and(body_json(json!({ "user_code": "AB12C" })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "status": "authorized",
                "access_token": "simkl-secret-tok"
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/oauth/mal/start"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "state": "st-mal-1",
                "poll_secret": "poll-secret-mal",
                "authorize_url": "https://myanimelist.net/v1/oauth2/authorize?state=st-mal-1",
                "expires_in": 300,
                "interval": 3
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/oauth/mal/poll"))
            .and(body_json(json!({ "state": "st-mal-1", "poll_secret": "wrong" })))
            .respond_with(
                ResponseTemplate::new(403).set_body_json(json!({ "error": "invalid_poll_secret" })),
            )
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/oauth/mal/poll"))
            .and(body_json(json!({ "state": "st-mal-1", "poll_secret": "poll-secret-mal" })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "status": "authorized",
                "access_token": "mal-access-secret",
                "refresh_token": "mal-refresh-secret",
                "expires_in": 2678400,
                "token_type": "Bearer"
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/oauth/mdblist/device/code"))
            .respond_with(
                ResponseTemplate::new(503)
                    .set_body_json(json!({ "error": "provider_not_configured" })),
            )
            .mount(&server)
            .await;

        let client = RelayOAuthClient::new(HttpClientFactory::new_default(), &server.uri(), None)
            .expect("client");

        let providers = client.fetch_providers().await.expect("providers");
        assert!(providers.trakt && providers.tmdb && providers.simkl && providers.anilist && providers.mal);
        assert!(!providers.mdblist);

        let tmdb_start = client.tmdb_start().await.expect("tmdb start");
        assert!(!format!("{tmdb_start:?}").contains("req-tok-secret"));
        match client
            .tmdb_poll(tmdb_start.request_token.expose_secret())
            .await
            .expect("tmdb poll")
        {
            RelayTmdbPollResult::Authorized {
                access_token,
                account_id,
            } => {
                assert_eq!(access_token.expose_secret(), "tmdb-v4-super-secret");
                assert_eq!(account_id, "acct-42");
            }
            other => panic!("unexpected TMDB poll: {other:?}"),
        }

        let simkl_start = client.simkl_start_pin().await.expect("simkl start");
        assert_eq!(simkl_start.user_code, "AB12C");
        match client.simkl_poll_pin("AB12C").await.expect("simkl poll") {
            RelaySimklPollResult::Authorized { access_token } => {
                assert_eq!(access_token.expose_secret(), "simkl-secret-tok");
            }
            other => panic!("unexpected Simkl poll: {other:?}"),
        }

        let mal_start = client.callback_start("mal").await.expect("mal start");
        assert!(!format!("{mal_start:?}").contains("poll-secret-mal"));
        assert!(client.callback_poll("mal", "st-mal-1", "wrong").await.is_err());
        match client
            .callback_poll("mal", "st-mal-1", mal_start.poll_secret.expose_secret())
            .await
            .expect("mal poll")
        {
            RelayOAuthPollResult::Authorized(tok) => {
                assert_eq!(tok.access_token.expose_secret(), "mal-access-secret");
                assert_eq!(
                    tok.refresh_token.as_ref().map(|s| s.expose_secret()),
                    Some("mal-refresh-secret")
                );
                assert!(!format!("{tok:?}").contains("mal-access-secret"));
                assert!(!format!("{tok:?}").contains("mal-refresh-secret"));
            }
            other => panic!("unexpected MAL poll: {other:?}"),
        }

        let mdb_err = client
            .mdblist_start_device()
            .await
            .expect_err("unconfigured mdblist must return error");
        assert!(mdb_err.to_string().contains("not configured"));
    }
}
