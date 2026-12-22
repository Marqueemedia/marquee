//! Trakt API v2 client (`api.trakt.tv`) for OAuth Device Flow, lists, charts, and watchlists.
//!
//! Owns `TraktClient`, OAuth device code & token refresh DTOs (`TraktDeviceCode`,
//! `TraktOAuthToken`, `TraktDevicePollResult`), list/chart/user-feed queries, URL target
//! parsing (`parse_trakt_list_url`), and typed `TraktApiError`.
//! Does *not* own import-list provider adaptation (`lists/trakt.rs`) or DB persistence
//! (`marquee-core`).
//!
//! # Protocol Quirks & Invariants
//! - Sends `trakt-api-version: 2`, `trakt-api-key: <client_id>`, and `User-Agent: Marquee/...`
//!   on every request, plus `Authorization: Bearer <access_token>` for OAuth endpoints.
//! - Trakt access tokens expire in 24 hours (March 2025 change) and refreshing rotates the
//!   `refresh_token`; callers must persist rotated tokens immediately outside write tx HTTP.
//! - Never hotlinks Trakt CDN artwork (`poster_url` is omitted so Marquee resolves TMDB art).
//! - Uses pooled `get_or_build_no_redirects`, `HttpResilience` (`2 RPS`), bounded reads, and
//!   strict URL/secret redaction on every error path.

use std::fmt;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use reqwest::StatusCode;
use secrecy::zeroize::Zeroize;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use url::Url;
use utoipa::ToSchema;

use marquee_domain::MediaType;

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, SMALL_MAX_RESPONSE_BYTES, read_limited_bytes,
    redact_secrets_in_text, redact_url_secrets, redact_urls_in_text, validate_base_url,
};
use crate::metadata::send_with_resilience;
use crate::resilience::HttpResilience;

pub const DEFAULT_TRAKT_BASE_URL: &str = "https://api.trakt.tv";
const TRAKT_TIMEOUT: Duration = Duration::from_secs(20);
const TRAKT_USER_AGENT: &str = concat!("Marquee/", env!("CARGO_PKG_VERSION"));

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TraktApiErrorKind {
    Unauthorized,
    Forbidden,
    NotFound,
    RateLimited,
    Http(u16),
}

#[derive(Debug, Clone)]
pub struct TraktApiError {
    pub kind: TraktApiErrorKind,
    pub message: String,
}

impl fmt::Display for TraktApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TraktApiError {}

impl TraktApiError {
    pub fn is_unauthorized(&self) -> bool {
        self.kind == TraktApiErrorKind::Unauthorized
    }

    pub fn is_rate_limited(&self) -> bool {
        self.kind == TraktApiErrorKind::RateLimited
    }
}

/// Encrypted-at-rest OAuth token bundle returned by Trakt Device Code & Refresh flows.
#[derive(Clone, Serialize, Deserialize)]
pub struct TraktOAuthToken {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
    pub created_at: i64,
}

impl Drop for TraktOAuthToken {
    fn drop(&mut self) {
        self.access_token.zeroize();
        self.refresh_token.zeroize();
    }
}

impl fmt::Debug for TraktOAuthToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TraktOAuthToken")
            .field("access_token", &"[REDACTED]")
            .field("refresh_token", &"[REDACTED]")
            .field("expires_in", &self.expires_in)
            .field("created_at", &self.created_at)
            .finish()
    }
}

impl TraktOAuthToken {
    /// Returns the UTC timestamp at which the access token expires.
    pub fn expires_at(&self) -> DateTime<Utc> {
        let secs = self.created_at.saturating_add(self.expires_in.max(0));
        DateTime::<Utc>::from_timestamp(secs, 0).unwrap_or_else(Utc::now)
    }

    /// Returns `true` when the access token is expired or within `leeway_secs` of expiring.
    pub fn needs_refresh(&self, leeway_secs: i64) -> bool {
        let now = Utc::now().timestamp();
        let exp = self.created_at.saturating_add(self.expires_in.max(0));
        now.saturating_add(leeway_secs.max(0)) >= exp
    }
}

/// Response from `POST /oauth/device/code`.
/// `device_code` is a bearer-equivalent OAuth secret and must never be returned to browsers
/// or printed in debug logs.
#[derive(Clone, Serialize, Deserialize)]
pub struct TraktDeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub verification_url: String,
    pub expires_in: u64,
    pub interval: u64,
}

impl fmt::Debug for TraktDeviceCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TraktDeviceCode")
            .field("device_code", &"[REDACTED]")
            .field("user_code", &self.user_code)
            .field("verification_url", &self.verification_url)
            .field("expires_in", &self.expires_in)
            .field("interval", &self.interval)
            .finish()
    }
}

/// Outcome of polling `POST /oauth/device/token`.
#[derive(Debug, Clone)]
pub enum TraktDevicePollResult {
    Authorized(TraktOAuthToken),
    Pending,
    SlowDown,
    Expired,
    Denied,
    AlreadyUsed,
    NotFound,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TraktTestOutcome {
    pub ok: bool,
    pub latency_ms: u64,
    pub has_client_secret: bool,
    pub username: Option<String>,
    pub vip: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraktUserProfile {
    pub username: String,
    pub slug: String,
    pub name: Option<String>,
    pub vip: bool,
    pub private: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TraktLastActivities {
    pub movies_watchlisted_at: Option<String>,
    pub shows_watchlisted_at: Option<String>,
}

impl TraktLastActivities {
    pub fn watchlist_watermark(&self) -> String {
        format!(
            "m:{}|s:{}",
            self.movies_watchlisted_at.as_deref().unwrap_or(""),
            self.shows_watchlisted_at.as_deref().unwrap_or("")
        )
    }
}

/// Provider-agnostic summary of a Trakt list (for Browse My Lists / Trending / Popular pickers).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TraktListSummary {
    pub id: i64,
    pub name: String,
    pub slug: String,
    pub username: String,
    pub description: Option<String>,
    pub item_count: Option<i32>,
    pub is_private: bool,
    pub likes: Option<i64>,
    pub url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TraktMediaKind {
    Movie,
    Show,
}

impl TraktMediaKind {
    fn path_segment(self) -> &'static str {
        match self {
            Self::Movie => "movies",
            Self::Show => "shows",
        }
    }

    fn to_domain(self) -> MediaType {
        match self {
            Self::Movie => MediaType::Movie,
            Self::Show => MediaType::Series,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TraktChartType {
    Trending,
    Popular,
    Anticipated,
    Boxoffice,
    Watched,
    Collected,
    Favorited,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum TraktPeriod {
    #[default]
    Weekly,
    Monthly,
    Yearly,
    All,
}

impl TraktPeriod {
    fn as_str(self) -> &'static str {
        match self {
            Self::Weekly => "weekly",
            Self::Monthly => "monthly",
            Self::Yearly => "yearly",
            Self::All => "all",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TraktUserFeed {
    Watchlist,
    Watched,
    Collection,
    Recommendations,
}

/// Optional Trakt v2 query filters (matching Sonarr v5 / Radarr Trakt list filters).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TraktQueryFilters {
    pub genres: Option<String>,
    pub years: Option<String>,
    pub rating: Option<String>,
    pub languages: Option<String>,
    pub certifications: Option<String>,
}

impl TraktQueryFilters {
    fn apply_to_url(&self, url: &mut Url) {
        let mut pairs = url.query_pairs_mut();
        if let Some(v) = clean_csv(&self.genres) {
            pairs.append_pair("genres", &v);
        }
        if let Some(v) = clean_trimmed(&self.years) {
            pairs.append_pair("years", &v);
        }
        if let Some(v) = normalize_rating_filter(&self.rating) {
            pairs.append_pair("ratings", &v);
        }
        if let Some(v) = clean_csv(&self.languages) {
            pairs.append_pair("languages", &v);
        }
        if let Some(v) = clean_csv(&self.certifications) {
            pairs.append_pair("certifications", &v);
        }
    }
}

fn clean_trimmed(val: &Option<String>) -> Option<String> {
    val.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn clean_csv(val: &Option<String>) -> Option<String> {
    let raw = val.as_deref()?.trim();
    if raw.is_empty() {
        return None;
    }
    let parts: Vec<String> = raw
        .split(',')
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| !p.is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join(","))
}

/// Accepts either a single minimum integer (`"70"` → `"70-100"`) or a range (`"70-95"`).
fn normalize_rating_filter(val: &Option<String>) -> Option<String> {
    let raw = val.as_deref()?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(min_score) = raw.parse::<u32>() {
        let clamped = min_score.min(100);
        return Some(format!("{clamped}-100"));
    }
    Some(raw.to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraktItem {
    pub rank: i32,
    pub media_type: MediaType,
    pub trakt_id: Option<i64>,
    pub tmdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub tvdb_id: Option<i32>,
    pub title: String,
    pub year: Option<i32>,
    pub overview: Option<String>,
    /// Trakt rating scaled to 0..100 for uniform comparison with `ImportList.min_rating`.
    pub score: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct TraktItemsPage {
    pub items: Vec<TraktItem>,
    pub raw_count: usize,
    pub page_count: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedTraktListTarget {
    pub username: String,
    pub list_slug: String,
}

/// Parses a Trakt custom list URL (`https://trakt.tv/users/{user}/lists/{slug}`),
/// `users/{user}/lists/{slug}`, or `{user}/{slug}`.
pub fn parse_trakt_list_url(raw: &str) -> Result<ParsedTraktListTarget> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("Trakt list target cannot be empty");
    }

    let path_str = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        let parsed = Url::parse(trimmed).context("Invalid Trakt list URL")?;
        let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
        if host != "trakt.tv" && !host.ends_with(".trakt.tv") {
            bail!("URL must point to trakt.tv");
        }
        parsed.path().to_string()
    } else {
        trimmed
            .split(['?', '#'])
            .next()
            .unwrap_or(trimmed)
            .to_string()
    };

    let segs: Vec<&str> = path_str
        .split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();

    let (username, slug) = match segs.as_slice() {
        ["users", user, "lists", slug, ..] => (*user, *slug),
        [user, "lists", slug, ..] => (*user, *slug),
        [user, slug] if *user != "users" && *slug != "watchlist" => (*user, *slug),
        _ => bail!(
            "Unrecognized Trakt list URL '{}'. Expected https://trakt.tv/users/<username>/lists/<list-slug> or <username>/<list-slug>",
            redact_urls_in_text(trimmed)
        ),
    };

    validate_trakt_slug_segment(username, "username")?;
    validate_trakt_slug_segment(slug, "list_slug")?;
    Ok(ParsedTraktListTarget {
        username: username.to_string(),
        list_slug: slug.to_string(),
    })
}

pub fn validate_trakt_slug_segment(seg: &str, field: &str) -> Result<()> {
    let trimmed = seg.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        bail!("Trakt {field} must be between 1 and 128 characters");
    }
    if trimmed == "."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.contains('?')
        || trimmed.contains('#')
    {
        bail!("Trakt {field} contains invalid path characters");
    }
    if trimmed.chars().any(char::is_control) {
        bail!("Trakt {field} contains control characters");
    }
    Ok(())
}

#[derive(Clone)]
pub struct TraktClient {
    http: HttpClientFactory,
    resilience: HttpResilience,
    base_url: String,
    client_id: SecretString,
    client_secret: Option<SecretString>,
}

impl fmt::Debug for TraktClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TraktClient")
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("client_id", &"[REDACTED]")
            .field(
                "has_client_secret",
                &self
                    .client_secret
                    .as_ref()
                    .is_some_and(|s| !s.expose_secret().trim().is_empty()),
            )
            .finish()
    }
}

impl TraktClient {
    /// Constructs a Trakt API v2 client targeting `base_url` (falling back to
    /// `DEFAULT_TRAKT_BASE_URL` when blank) with SSRF-checked URL validation.
    pub fn new(
        http: HttpClientFactory,
        base_url: &str,
        client_id: SecretString,
        client_secret: Option<SecretString>,
    ) -> Result<Self> {
        let base = validate_base_url(base_url, DEFAULT_TRAKT_BASE_URL)?;
        if client_id.expose_secret().trim().is_empty() {
            bail!("Trakt Client ID cannot be empty");
        }
        let cleaned_secret = client_secret.filter(|s| !s.expose_secret().trim().is_empty());
        Ok(Self {
            http,
            resilience: HttpResilience::new(),
            base_url: base.trim_end_matches('/').to_string(),
            client_id,
            client_secret: cleaned_secret,
        })
    }

    pub fn with_resilience(mut self, resilience: HttpResilience) -> Self {
        self.resilience = resilience;
        self
    }

    pub fn has_client_secret(&self) -> bool {
        self.client_secret.is_some()
    }

    fn require_client_secret(&self) -> Result<&str> {
        self.client_secret
            .as_ref()
            .map(|s| s.expose_secret().trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("Trakt Client Secret is required for OAuth"))
    }

    fn build_url(&self, path: &str) -> Result<Url> {
        let full = format!("{}{}", self.base_url, path);
        Url::parse(&full).context("Invalid Trakt API URL")
    }

    fn build_url_segments(&self, segments: &[&str]) -> Result<Url> {
        let mut url = Url::parse(&self.base_url).context("Invalid Trakt base URL")?;
        {
            let mut segs = url
                .path_segments_mut()
                .map_err(|_| anyhow::anyhow!("Invalid Trakt base URL"))?;
            for segment in segments {
                segs.push(segment.trim());
            }
        }
        Ok(url)
    }

    fn apply_headers(
        &self,
        req: reqwest::RequestBuilder,
        access_token: Option<&str>,
    ) -> reqwest::RequestBuilder {
        let req = req
            .timeout(TRAKT_TIMEOUT)
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .header("trakt-api-version", "2")
            .header("trakt-api-key", self.client_id.expose_secret().trim())
            .header("User-Agent", TRAKT_USER_AGENT);
        match access_token.map(str::trim).filter(|s| !s.is_empty()) {
            Some(tok) => req.bearer_auth(tok),
            None => req,
        }
    }

    async fn get_bytes(
        &self,
        url: &Url,
        access_token: Option<&str>,
        max_bytes: usize,
    ) -> Result<(Vec<u8>, Option<u32>)> {
        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await?;
        let res = send_with_resilience(&self.resilience, "trakt", || {
            self.apply_headers(client.get(url.clone()), access_token)
        })
        .await
        .map_err(|e| {
            anyhow::anyhow!(
                "Trakt request failed: {}",
                redact_secrets_in_text(&e.to_string())
            )
        })?;

        let status = res.status();
        let page_count = res
            .headers()
            .get("x-pagination-page-count")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u32>().ok());

        if !status.is_success() {
            let body_snippet = read_limited_bytes(res, 2048)
                .await
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .unwrap_or_default();
            return Err(classify_trakt_status(status, &body_snippet));
        }

        let bytes = read_limited_bytes(res, max_bytes)
            .await
            .context("Failed reading Trakt response body")?;
        Ok((bytes, page_count))
    }

    /// Starts Trakt OAuth 2.0 Device Code authorization (`POST /oauth/device/code`).
    pub async fn start_device_auth(&self) -> Result<TraktDeviceCode> {
        let url = self.build_url("/oauth/device/code")?;
        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await?;
        let payload = serde_json::json!({
            "client_id": self.client_id.expose_secret().trim(),
        });
        let res = send_with_resilience(&self.resilience, "trakt", || {
            self.apply_headers(client.post(url.clone()).json(&payload), None)
        })
        .await
        .map_err(|e| {
            anyhow::anyhow!(
                "Trakt device auth start failed: {}",
                redact_secrets_in_text(&e.to_string())
            )
        })?;
        let status = res.status();
        if !status.is_success() {
            let snippet = read_limited_bytes(res, 2048)
                .await
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .unwrap_or_default();
            return Err(classify_trakt_status(status, &snippet));
        }
        let bytes = read_limited_bytes(res, SMALL_MAX_RESPONSE_BYTES).await?;
        let raw: RawDeviceCode =
            serde_json::from_slice(&bytes).context("Failed parsing Trakt device code response")?;
        Ok(TraktDeviceCode {
            device_code: raw.device_code,
            user_code: raw.user_code,
            verification_url: raw.verification_url,
            expires_in: raw.expires_in.clamp(60, 3600),
            interval: raw.interval.clamp(2, 30),
        })
    }

    /// Polls `POST /oauth/device/token` once for an issued device code.
    /// Does not retry 4xx polling responses (`400` pending, `409` used, `410` expired, `418` denied).
    pub async fn poll_device_token(&self, device_code: &str) -> Result<TraktDevicePollResult> {
        let secret = self.require_client_secret()?;
        let url = self.build_url("/oauth/device/token")?;
        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await?;
        let payload = serde_json::json!({
            "code": device_code.trim(),
            "client_id": self.client_id.expose_secret().trim(),
            "client_secret": secret,
        });
        let res = self
            .apply_headers(client.post(url).json(&payload), None)
            .send()
            .await
            .map_err(|e| {
                anyhow::anyhow!(
                    "Trakt device token poll failed: {}",
                    redact_secrets_in_text(&e.without_url().to_string())
                )
            })?;
        match res.status() {
            StatusCode::OK => {
                let bytes = read_limited_bytes(res, SMALL_MAX_RESPONSE_BYTES).await?;
                let raw: RawOAuthToken = serde_json::from_slice(&bytes)
                    .context("Failed parsing Trakt OAuth token response")?;
                Ok(TraktDevicePollResult::Authorized(raw.into_token()))
            }
            StatusCode::BAD_REQUEST => Ok(TraktDevicePollResult::Pending),
            StatusCode::NOT_FOUND => Ok(TraktDevicePollResult::NotFound),
            StatusCode::CONFLICT => Ok(TraktDevicePollResult::AlreadyUsed),
            StatusCode::GONE => Ok(TraktDevicePollResult::Expired),
            status if status.as_u16() == 418 => Ok(TraktDevicePollResult::Denied),
            StatusCode::TOO_MANY_REQUESTS => Ok(TraktDevicePollResult::SlowDown),
            status => {
                let snippet = read_limited_bytes(res, 2048)
                    .await
                    .ok()
                    .and_then(|b| String::from_utf8(b).ok())
                    .unwrap_or_default();
                Err(classify_trakt_status(status, &snippet))
            }
        }
    }

    /// Refreshes an expired/expiring Trakt OAuth token (`POST /oauth/token`).
    /// Trakt rotates `refresh_token` on every refresh; callers must persist the returned bundle.
    pub async fn refresh_access_token(&self, refresh_token: &str) -> Result<TraktOAuthToken> {
        let secret = self.require_client_secret()?;
        let url = self.build_url("/oauth/token")?;
        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await?;
        let payload = serde_json::json!({
            "refresh_token": refresh_token.trim(),
            "client_id": self.client_id.expose_secret().trim(),
            "client_secret": secret,
            "redirect_uri": "urn:ietf:wg:oauth:2.0:oob",
            "grant_type": "refresh_token",
        });
        // Trakt rotates and invalidates `refresh_token` on first processing, so we pace
        // proactively without auto-retrying transport/5xx errors that could replay a spent token.
        self.resilience.acquire_rate_limit("metadata:trakt", 2).await;
        let res = self
            .apply_headers(client.post(url).json(&payload), None)
            .send()
            .await
            .map_err(|e| {
                anyhow::anyhow!(
                    "Trakt token refresh failed: {}",
                    redact_secrets_in_text(&e.without_url().to_string())
                )
            })?;
        let status = res.status();
        if !status.is_success() {
            let snippet = read_limited_bytes(res, 2048)
                .await
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .unwrap_or_default();
            if status == StatusCode::BAD_REQUEST || status == StatusCode::UNAUTHORIZED {
                return Err(TraktApiError {
                    kind: TraktApiErrorKind::Unauthorized,
                    message: "Trakt OAuth refresh token was rejected or revoked (reconnect Trakt)"
                        .to_string(),
                }
                .into());
            }
            return Err(classify_trakt_status(status, &snippet));
        }
        let bytes = read_limited_bytes(res, SMALL_MAX_RESPONSE_BYTES).await?;
        let raw: RawOAuthToken = serde_json::from_slice(&bytes)
            .context("Failed parsing Trakt refreshed OAuth token")?;
        Ok(raw.into_token())
    }

    /// Best-effort revocation of a Trakt OAuth token on disconnect (`POST /oauth/revoke`).
    pub async fn revoke_token(&self, access_token: &str) -> Result<()> {
        let Some(secret) = self
            .client_secret
            .as_ref()
            .map(|s| s.expose_secret().trim())
            .filter(|s| !s.is_empty())
        else {
            return Ok(());
        };
        let url = self.build_url("/oauth/revoke")?;
        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await?;
        let payload = serde_json::json!({
            "token": access_token.trim(),
            "client_id": self.client_id.expose_secret().trim(),
            "client_secret": secret,
        });
        let _ = self
            .apply_headers(client.post(url).json(&payload), None)
            .send()
            .await;
        Ok(())
    }

    /// Verifies connectivity and `client_id` validity (and optional OAuth token profile).
    pub async fn test_connection(&self, access_token: Option<&str>) -> Result<TraktTestOutcome> {
        let start = Instant::now();
        if let Some(tok) = access_token.map(str::trim).filter(|s| !s.is_empty()) {
            let profile = self.get_user_settings(tok).await?;
            return Ok(TraktTestOutcome {
                ok: true,
                latency_ms: start.elapsed().as_millis() as u64,
                has_client_secret: self.has_client_secret(),
                username: Some(profile.username),
                vip: profile.vip,
            });
        }
        let mut url = self.build_url("/movies/popular")?;
        url.query_pairs_mut()
            .append_pair("page", "1")
            .append_pair("limit", "1");
        let (bytes, _) = self.get_bytes(&url, None, SMALL_MAX_RESPONSE_BYTES).await?;
        let _: Vec<serde_json::Value> =
            serde_json::from_slice(&bytes).context("Unexpected Trakt API response payload")?;
        Ok(TraktTestOutcome {
            ok: true,
            latency_ms: start.elapsed().as_millis() as u64,
            has_client_secret: self.has_client_secret(),
            username: None,
            vip: false,
        })
    }

    /// Fetches authenticated user profile via `GET /users/settings`.
    pub async fn get_user_settings(&self, access_token: &str) -> Result<TraktUserProfile> {
        let url = self.build_url("/users/settings")?;
        let (bytes, _) = self
            .get_bytes(&url, Some(access_token), SMALL_MAX_RESPONSE_BYTES)
            .await?;
        let raw: RawUserSettings = serde_json::from_slice(&bytes)
            .context("Failed parsing Trakt /users/settings response")?;
        let slug = raw
            .user
            .ids
            .slug
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| raw.user.username.clone());
        Ok(TraktUserProfile {
            username: raw.user.username,
            slug,
            name: raw.user.name.filter(|s| !s.trim().is_empty()),
            vip: raw.user.vip,
            private: raw.user.private,
        })
    }

    /// Fetches lightweight change timestamps via `GET /sync/last_activities`.
    pub async fn get_last_activities(&self, access_token: &str) -> Result<TraktLastActivities> {
        let url = self.build_url("/sync/last_activities")?;
        let (bytes, _) = self
            .get_bytes(&url, Some(access_token), SMALL_MAX_RESPONSE_BYTES)
            .await?;
        let raw: RawLastActivities = serde_json::from_slice(&bytes)
            .context("Failed parsing Trakt /sync/last_activities response")?;
        Ok(TraktLastActivities {
            movies_watchlisted_at: raw.movies.and_then(|m| m.watchlisted_at),
            shows_watchlisted_at: raw.shows.and_then(|s| s.watchlisted_at),
        })
    }

    /// Lists the OAuth user's personal custom lists (`GET /users/me/lists`).
    pub async fn list_user_lists(&self, access_token: &str) -> Result<Vec<TraktListSummary>> {
        let url = self.build_url("/users/me/lists")?;
        let (bytes, _) = self
            .get_bytes(&url, Some(access_token), DEFAULT_MAX_RESPONSE_BYTES)
            .await?;
        let raw: Vec<RawTraktList> =
            serde_json::from_slice(&bytes).context("Failed parsing Trakt /users/me/lists")?;
        Ok(raw.into_iter().filter_map(RawTraktList::into_summary).collect())
    }

    /// Lists Trakt's trending or popular public custom lists (`GET /lists/{trending|popular}`).
    pub async fn list_public_lists(&self, scope: &str, limit: u32) -> Result<Vec<TraktListSummary>> {
        let endpoint = match scope.trim().to_ascii_lowercase().as_str() {
            "trending" => "/lists/trending",
            "popular" | "top" => "/lists/popular",
            other => bail!("Unsupported Trakt public list scope '{other}'"),
        };
        let mut url = self.build_url(endpoint)?;
        url.query_pairs_mut()
            .append_pair("page", "1")
            .append_pair("limit", &limit.clamp(1, 50).to_string());
        let (bytes, _) = self
            .get_bytes(&url, None, DEFAULT_MAX_RESPONSE_BYTES)
            .await?;
        let raw: Vec<RawPublicListWrapper> =
            serde_json::from_slice(&bytes).context("Failed parsing Trakt public lists")?;
        Ok(raw
            .into_iter()
            .filter_map(|w| w.list.into_summary())
            .collect())
    }

    /// Fetches a global Trakt chart (Trending, Popular, Anticipated, Box Office, Watched, Collected, Favorited).
    pub async fn fetch_chart(
        &self,
        media: TraktMediaKind,
        chart: TraktChartType,
        period: Option<TraktPeriod>,
        filters: &TraktQueryFilters,
        page: u32,
        limit: u32,
    ) -> Result<TraktItemsPage> {
        let effective_media = if chart == TraktChartType::Boxoffice {
            TraktMediaKind::Movie
        } else {
            media
        };
        let seg = effective_media.path_segment();
        let period_str = period.unwrap_or_default().as_str();
        let path = match chart {
            TraktChartType::Trending => format!("/{seg}/trending"),
            TraktChartType::Popular => format!("/{seg}/popular"),
            TraktChartType::Anticipated => format!("/{seg}/anticipated"),
            TraktChartType::Boxoffice => "/movies/boxoffice".to_string(),
            TraktChartType::Watched => format!("/{seg}/watched/{period_str}"),
            TraktChartType::Collected => format!("/{seg}/collected/{period_str}"),
            TraktChartType::Favorited => format!("/{seg}/favorited/{period_str}"),
        };
        let mut url = self.build_url(&path)?;
        {
            let mut qp = url.query_pairs_mut();
            qp.append_pair("extended", "full");
            if chart != TraktChartType::Boxoffice {
                qp.append_pair("page", &page.max(1).to_string());
                qp.append_pair("limit", &limit.clamp(1, 100).to_string());
            }
        }
        if chart != TraktChartType::Boxoffice {
            filters.apply_to_url(&mut url);
        }

        let (bytes, page_count) = self
            .get_bytes(&url, None, DEFAULT_MAX_RESPONSE_BYTES)
            .await?;
        let rank_offset = (page.saturating_sub(1) as i32).saturating_mul(limit as i32);

        if chart == TraktChartType::Popular {
            let rows: Vec<RawTraktMedia> =
                serde_json::from_slice(&bytes).context("Failed parsing Trakt popular chart")?;
            let raw_count = rows.len();
            let items = rows
                .into_iter()
                .enumerate()
                .filter_map(|(idx, m)| {
                    m.into_item(rank_offset + idx as i32 + 1, effective_media.to_domain())
                })
                .collect();
            return Ok(TraktItemsPage {
                items,
                raw_count,
                page_count,
            });
        }

        let rows: Vec<RawChartWrapper> =
            serde_json::from_slice(&bytes).context("Failed parsing Trakt chart response")?;
        let raw_count = rows.len();
        let items = rows
            .into_iter()
            .enumerate()
            .filter_map(|(idx, w)| {
                let rank = rank_offset + idx as i32 + 1;
                match effective_media {
                    TraktMediaKind::Movie => w.movie.and_then(|m| m.into_item(rank, MediaType::Movie)),
                    TraktMediaKind::Show => w.show.and_then(|s| s.into_item(rank, MediaType::Series)),
                }
            })
            .collect();
        Ok(TraktItemsPage {
            items,
            raw_count,
            page_count: if chart == TraktChartType::Boxoffice {
                Some(1)
            } else {
                page_count
            },
        })
    }

    /// Fetches a user custom list (`GET /users/{username}/lists/{list_slug}/items/{type}`).
    pub async fn fetch_custom_list(
        &self,
        username: &str,
        list_slug: &str,
        media: Option<TraktMediaKind>,
        access_token: Option<&str>,
        page: u32,
        limit: u32,
    ) -> Result<TraktItemsPage> {
        validate_trakt_slug_segment(username, "username")?;
        validate_trakt_slug_segment(list_slug, "list_slug")?;
        let type_seg = match media {
            Some(TraktMediaKind::Movie) => "movies",
            Some(TraktMediaKind::Show) => "shows",
            None => "movies,shows",
        };
        let mut url =
            self.build_url_segments(&["users", username, "lists", list_slug, "items", type_seg])?;
        url.query_pairs_mut()
            .append_pair("extended", "full")
            .append_pair("page", &page.max(1).to_string())
            .append_pair("limit", &limit.clamp(1, 100).to_string());

        let (bytes, page_count) = self
            .get_bytes(&url, access_token, DEFAULT_MAX_RESPONSE_BYTES)
            .await?;
        parse_mixed_list_entries(&bytes, page, limit, page_count)
    }

    /// Fetches the authenticated user's personal watchlist (`GET /sync/watchlist` or
    /// `GET /sync/watchlist/{movies|shows}`).
    /// Note: Trakt `/sync/watchlist/{type}` does NOT accept comma-separated `movies,shows`.
    pub async fn fetch_sync_watchlist(
        &self,
        access_token: &str,
        media: Option<TraktMediaKind>,
        page: u32,
        limit: u32,
    ) -> Result<TraktItemsPage> {
        let mut url = match media {
            Some(TraktMediaKind::Movie) => self.build_url("/sync/watchlist/movies")?,
            Some(TraktMediaKind::Show) => self.build_url("/sync/watchlist/shows")?,
            None => self.build_url("/sync/watchlist")?,
        };
        url.query_pairs_mut()
            .append_pair("extended", "full")
            .append_pair("page", &page.max(1).to_string())
            .append_pair("limit", &limit.clamp(1, 100).to_string());

        let (bytes, page_count) = self
            .get_bytes(&url, Some(access_token), DEFAULT_MAX_RESPONSE_BYTES)
            .await?;
        parse_mixed_list_entries(&bytes, page, limit, page_count)
    }

    /// Fetches a Trakt user feed (`watchlist`, `watched`, `collection`, or `recommendations`).
    pub async fn fetch_user_feed(
        &self,
        feed: TraktUserFeed,
        username: Option<&str>,
        media: TraktMediaKind,
        access_token: Option<&str>,
        page: u32,
        limit: u32,
    ) -> Result<TraktItemsPage> {
        let seg = media.path_segment();
        let clean_user = username.map(str::trim).filter(|s| !s.is_empty());
        if let Some(u) = clean_user {
            validate_trakt_slug_segment(u, "username")?;
        }

        match feed {
            TraktUserFeed::Watchlist => {
                let mut url = match clean_user {
                    Some(u) => self.build_url_segments(&["users", u, "watchlist", seg])?,
                    None => self.build_url_segments(&["sync", "watchlist", seg])?,
                };
                url.query_pairs_mut()
                    .append_pair("extended", "full")
                    .append_pair("page", &page.max(1).to_string())
                    .append_pair("limit", &limit.clamp(1, 100).to_string());
                let (bytes, page_count) = self
                    .get_bytes(&url, access_token, DEFAULT_MAX_RESPONSE_BYTES)
                    .await?;
                parse_mixed_list_entries(&bytes, page, limit, page_count)
            }
            TraktUserFeed::Watched => {
                let mut url = match clean_user {
                    Some(u) => self.build_url_segments(&["users", u, "watched", seg])?,
                    None => self.build_url_segments(&["sync", "watched", seg])?,
                };
                // Pass `noseasons` for watched shows so Trakt omits per-episode watch trees
                // that can easily exceed DEFAULT_MAX_RESPONSE_BYTES for active users.
                let extended = match media {
                    TraktMediaKind::Show => "noseasons",
                    TraktMediaKind::Movie => "full",
                };
                url.query_pairs_mut().append_pair("extended", extended);
                let (bytes, _) = self
                    .get_bytes(&url, access_token, DEFAULT_MAX_RESPONSE_BYTES)
                    .await?;
                let rows: Vec<RawChartWrapper> = serde_json::from_slice(&bytes)
                    .context("Failed parsing Trakt watched feed")?;
                let raw_count = rows.len();
                let items = rows
                    .into_iter()
                    .enumerate()
                    .filter_map(|(idx, w)| match media {
                        TraktMediaKind::Movie => {
                            w.movie.and_then(|m| m.into_item(idx as i32 + 1, MediaType::Movie))
                        }
                        TraktMediaKind::Show => {
                            w.show.and_then(|s| s.into_item(idx as i32 + 1, MediaType::Series))
                        }
                    })
                    .collect();
                Ok(TraktItemsPage {
                    items,
                    raw_count,
                    page_count: Some(1),
                })
            }
            TraktUserFeed::Collection => {
                let mut url = match clean_user {
                    Some(u) => self.build_url_segments(&["users", u, "collection", seg])?,
                    None => self.build_url_segments(&["sync", "collection", seg])?,
                };
                url.query_pairs_mut().append_pair("extended", "full");
                let (bytes, _) = self
                    .get_bytes(&url, access_token, DEFAULT_MAX_RESPONSE_BYTES)
                    .await?;
                let rows: Vec<RawChartWrapper> = serde_json::from_slice(&bytes)
                    .context("Failed parsing Trakt collection feed")?;
                let raw_count = rows.len();
                let items = rows
                    .into_iter()
                    .enumerate()
                    .filter_map(|(idx, w)| match media {
                        TraktMediaKind::Movie => {
                            w.movie.and_then(|m| m.into_item(idx as i32 + 1, MediaType::Movie))
                        }
                        TraktMediaKind::Show => {
                            w.show.and_then(|s| s.into_item(idx as i32 + 1, MediaType::Series))
                        }
                    })
                    .collect();
                Ok(TraktItemsPage {
                    items,
                    raw_count,
                    page_count: Some(1),
                })
            }
            TraktUserFeed::Recommendations => {
                let tok = access_token
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        anyhow::anyhow!("Trakt recommendations require OAuth authentication")
                    })?;
                let path = format!("/recommendations/{seg}");
                let mut url = self.build_url(&path)?;
                url.query_pairs_mut()
                    .append_pair("extended", "full")
                    .append_pair("limit", &limit.clamp(1, 100).to_string());
                let (bytes, _) = self
                    .get_bytes(&url, Some(tok), DEFAULT_MAX_RESPONSE_BYTES)
                    .await?;
                let rows: Vec<RawTraktMedia> = serde_json::from_slice(&bytes)
                    .context("Failed parsing Trakt recommendations")?;
                let raw_count = rows.len();
                let items = rows
                    .into_iter()
                    .enumerate()
                    .filter_map(|(idx, m)| m.into_item(idx as i32 + 1, media.to_domain()))
                    .collect();
                Ok(TraktItemsPage {
                    items,
                    raw_count,
                    page_count: Some(1),
                })
            }
        }
    }
}

fn classify_trakt_status(status: StatusCode, body_snippet: &str) -> anyhow::Error {
    let clean = redact_secrets_in_text(body_snippet.trim());
    let detail = if clean.is_empty() {
        String::new()
    } else {
        format!(": {}", clean.chars().take(180).collect::<String>())
    };
    let (kind, message) = match status {
        StatusCode::UNAUTHORIZED => (
            TraktApiErrorKind::Unauthorized,
            format!("Trakt rejected credentials (HTTP 401){detail}"),
        ),
        StatusCode::FORBIDDEN => (
            TraktApiErrorKind::Forbidden,
            format!("Trakt denied access — list may be private or OAuth required (HTTP 403){detail}"),
        ),
        StatusCode::NOT_FOUND => (
            TraktApiErrorKind::NotFound,
            format!("Trakt resource not found (HTTP 404){detail}"),
        ),
        StatusCode::TOO_MANY_REQUESTS => (
            TraktApiErrorKind::RateLimited,
            format!("Trakt API rate limit exceeded (HTTP 429){detail}"),
        ),
        _ => (
            TraktApiErrorKind::Http(status.as_u16()),
            format!("Trakt API error HTTP {}{detail}", status.as_u16()),
        ),
    };
    TraktApiError { kind, message }.into()
}

fn parse_mixed_list_entries(
    bytes: &[u8],
    page: u32,
    limit: u32,
    page_count: Option<u32>,
) -> Result<TraktItemsPage> {
    let rows: Vec<RawListEntry> =
        serde_json::from_slice(bytes).context("Failed parsing Trakt list items response")?;
    let raw_count = rows.len();
    let rank_offset = (page.saturating_sub(1) as i32).saturating_mul(limit as i32);
    let items = rows
        .into_iter()
        .enumerate()
        .filter_map(|(idx, entry)| {
            let rank = entry.rank.unwrap_or(rank_offset + idx as i32 + 1);
            match entry.entry_type.as_deref() {
                Some("movie") => entry.movie.and_then(|m| m.into_item(rank, MediaType::Movie)),
                Some("show") => entry.show.and_then(|s| s.into_item(rank, MediaType::Series)),
                // Skip explicit non-title entries (`season`, `episode`, `person`) even though
                // Trakt includes the parent `show` object on season/episode watchlist items.
                Some(_) => None,
                None => {
                    if let Some(m) = entry.movie {
                        m.into_item(rank, MediaType::Movie)
                    } else if let Some(s) = entry.show {
                        s.into_item(rank, MediaType::Series)
                    } else {
                        None
                    }
                }
            }
        })
        .collect();
    Ok(TraktItemsPage {
        items,
        raw_count,
        page_count,
    })
}

#[derive(Deserialize)]
struct RawDeviceCode {
    device_code: String,
    user_code: String,
    verification_url: String,
    #[serde(default = "default_device_expires")]
    expires_in: u64,
    #[serde(default = "default_device_interval")]
    interval: u64,
}

fn default_device_expires() -> u64 {
    600
}
fn default_device_interval() -> u64 {
    5
}

#[derive(Deserialize)]
struct RawOAuthToken {
    access_token: String,
    refresh_token: String,
    #[serde(default = "default_token_expires")]
    expires_in: i64,
    #[serde(default)]
    created_at: Option<i64>,
}

fn default_token_expires() -> i64 {
    86_400
}

impl RawOAuthToken {
    fn into_token(self) -> TraktOAuthToken {
        TraktOAuthToken {
            access_token: self.access_token,
            refresh_token: self.refresh_token,
            expires_in: self.expires_in.max(60),
            created_at: self.created_at.unwrap_or_else(|| Utc::now().timestamp()),
        }
    }
}

#[derive(Deserialize)]
struct RawUserSettings {
    user: RawUserObj,
}

#[derive(Deserialize)]
struct RawUserObj {
    username: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    vip: bool,
    #[serde(default)]
    private: bool,
    #[serde(default)]
    ids: RawUserIds,
}

#[derive(Default, Deserialize)]
struct RawUserIds {
    #[serde(default)]
    slug: Option<String>,
}

#[derive(Deserialize)]
struct RawLastActivities {
    #[serde(default)]
    movies: Option<RawActivitySection>,
    #[serde(default)]
    shows: Option<RawActivitySection>,
}

#[derive(Deserialize)]
struct RawActivitySection {
    #[serde(default)]
    watchlisted_at: Option<String>,
}

#[derive(Deserialize)]
struct RawPublicListWrapper {
    list: RawTraktList,
}

#[derive(Deserialize)]
struct RawTraktList {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    privacy: Option<String>,
    #[serde(default)]
    item_count: Option<i32>,
    #[serde(default)]
    likes: Option<i64>,
    ids: RawTraktListIds,
    #[serde(default)]
    user: Option<RawUserObj>,
}

#[derive(Deserialize)]
struct RawTraktListIds {
    trakt: i64,
    #[serde(default)]
    slug: Option<String>,
}

impl RawTraktList {
    fn into_summary(self) -> Option<TraktListSummary> {
        let slug = self
            .ids
            .slug
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| self.ids.trakt.to_string());
        let username = self
            .user
            .as_ref()
            .and_then(|u| {
                u.ids
                    .slug
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| {
                        let name = u.username.trim();
                        (!name.is_empty()).then(|| name.to_string())
                    })
            })
            .unwrap_or_else(|| "me".to_string());
        let is_private = matches!(
            self.privacy.as_deref(),
            Some("private" | "friends" | "link")
        );
        let url = format!("https://trakt.tv/users/{username}/lists/{slug}");
        Some(TraktListSummary {
            id: self.ids.trakt,
            name: self.name,
            slug,
            username,
            description: self.description.filter(|s| !s.trim().is_empty()),
            item_count: self.item_count,
            is_private,
            likes: self.likes,
            url,
        })
    }
}

#[derive(Deserialize)]
struct RawChartWrapper {
    #[serde(default)]
    movie: Option<RawTraktMedia>,
    #[serde(default)]
    show: Option<RawTraktMedia>,
}

#[derive(Deserialize)]
struct RawListEntry {
    #[serde(default)]
    rank: Option<i32>,
    #[serde(rename = "type", default)]
    entry_type: Option<String>,
    #[serde(default)]
    movie: Option<RawTraktMedia>,
    #[serde(default)]
    show: Option<RawTraktMedia>,
}

#[derive(Deserialize)]
struct RawTraktMedia {
    title: String,
    #[serde(default)]
    year: Option<i32>,
    #[serde(default)]
    ids: RawTraktIds,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    rating: Option<f64>,
}

#[derive(Default, Deserialize)]
struct RawTraktIds {
    #[serde(default)]
    trakt: Option<i64>,
    #[serde(default)]
    imdb: Option<String>,
    #[serde(default)]
    tmdb: Option<i32>,
    #[serde(default)]
    tvdb: Option<i32>,
}

impl RawTraktMedia {
    fn into_item(self, rank: i32, media_type: MediaType) -> Option<TraktItem> {
        let title = self.title.trim().to_string();
        if title.is_empty() {
            return None;
        }
        let tmdb_id = self.ids.tmdb.filter(|&v| v > 0);
        let tvdb_id = self.ids.tvdb.filter(|&v| v > 0);
        let imdb_id = self
            .ids
            .imdb
            .as_deref()
            .map(str::trim)
            .filter(|s| s.starts_with("tt") && s.len() > 2)
            .map(ToString::to_string);
        if tmdb_id.is_none() && imdb_id.is_none() && tvdb_id.is_none() {
            return None;
        }
        // Trakt ratings are 0.0..=10.0; scale to 0..=100 for ImportList.min_rating parity.
        let score = self
            .rating
            .filter(|r| r.is_finite() && *r > 0.0)
            .map(|r| (r * 10.0).clamp(0.0, 100.0));
        Some(TraktItem {
            rank,
            media_type,
            trakt_id: self.ids.trakt,
            tmdb_id,
            imdb_id,
            tvdb_id,
            title,
            year: self.year,
            overview: self.overview.filter(|s| !s.trim().is_empty()),
            score,
        })
    }
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{body_json, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    #[test]
    fn parses_trakt_list_urls_and_rejects_bad_hosts() {
        let p1 = parse_trakt_list_url("https://trakt.tv/users/alice/lists/sci-fi-top").unwrap();
        assert_eq!(p1.username, "alice");
        assert_eq!(p1.list_slug, "sci-fi-top");

        let p2 = parse_trakt_list_url("users/bob/lists/anime-2026?sort=rank,asc").unwrap();
        assert_eq!(p2.username, "bob");
        assert_eq!(p2.list_slug, "anime-2026");

        let p3 = parse_trakt_list_url("carol/favorites").unwrap();
        assert_eq!(p3.username, "carol");
        assert_eq!(p3.list_slug, "favorites");

        assert!(parse_trakt_list_url("https://evil.example/users/a/lists/b").is_err());
        assert!(parse_trakt_list_url("alice/watchlist").is_err());
    }

    #[tokio::test]
    async fn device_auth_start_poll_and_token_refresh_roundtrip() {
        let srv = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/oauth/device/code"))
            .and(header("trakt-api-version", "2"))
            .and(header("trakt-api-key", "cid-123"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "device_code": "dev-abc",
                "user_code": "WXYZ-1234",
                "verification_url": "https://trakt.tv/activate",
                "expires_in": 600,
                "interval": 5
            })))
            .mount(&srv)
            .await;

        Mock::given(method("POST"))
            .and(path("/oauth/device/token"))
            .and(body_json(serde_json::json!({
                "code": "dev-pending",
                "client_id": "cid-123",
                "client_secret": "sec-456"
            })))
            .respond_with(ResponseTemplate::new(400))
            .mount(&srv)
            .await;

        Mock::given(method("POST"))
            .and(path("/oauth/device/token"))
            .and(body_json(serde_json::json!({
                "code": "dev-abc",
                "client_id": "cid-123",
                "client_secret": "sec-456"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "tok-1",
                "token_type": "bearer",
                "expires_in": 86400,
                "refresh_token": "ref-1",
                "scope": "public",
                "created_at": 1_700_000_000i64
            })))
            .mount(&srv)
            .await;

        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "tok-2",
                "token_type": "bearer",
                "expires_in": 86400,
                "refresh_token": "ref-2",
                "created_at": Utc::now().timestamp()
            })))
            .mount(&srv)
            .await;

        let client = TraktClient::new(
            HttpClientFactory::new_default(),
            &srv.uri(),
            SecretString::from("cid-123".to_string()),
            Some(SecretString::from("sec-456".to_string())),
        )
        .unwrap();

        let code = client.start_device_auth().await.unwrap();
        assert_eq!(code.user_code, "WXYZ-1234");
        assert_eq!(code.device_code, "dev-abc");

        let pending = client.poll_device_token("dev-pending").await.unwrap();
        assert!(matches!(pending, TraktDevicePollResult::Pending));

        let authed = client.poll_device_token("dev-abc").await.unwrap();
        let TraktDevicePollResult::Authorized(tok) = authed else {
            panic!("expected authorized token");
        };
        assert_eq!(tok.access_token, "tok-1");
        assert_eq!(tok.refresh_token, "ref-1");
        assert!(tok.needs_refresh(300));

        let refreshed = client.refresh_access_token(&tok.refresh_token).await.unwrap();
        assert_eq!(refreshed.access_token, "tok-2");
        assert_eq!(refreshed.refresh_token, "ref-2");
        assert!(!refreshed.needs_refresh(300));
    }

    #[tokio::test]
    async fn fetch_chart_applies_filters_and_classifies_unauthorized() {
        let srv = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/movies/trending"))
            .and(header("trakt-api-version", "2"))
            .and(header("trakt-api-key", "cid-123"))
            .and(query_param("extended", "full"))
            .and(query_param("genres", "action,sci-fi"))
            .and(query_param("years", "2020-2026"))
            .and(query_param("ratings", "75-100"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("x-pagination-page-count", "3")
                    .set_body_json(serde_json::json!([
                        {
                            "watchers": 420,
                            "movie": {
                                "title": "Dune: Part Two",
                                "year": 2024,
                                "ids": { "trakt": 1, "tmdb": 693134, "imdb": "tt15239678" },
                                "overview": "Paul Atreides unites with the Fremen.",
                                "rating": 8.4
                            }
                        }
                    ])),
            )
            .mount(&srv)
            .await;

        Mock::given(method("GET"))
            .and(path("/users/settings"))
            .respond_with(ResponseTemplate::new(401).set_body_string("invalid token"))
            .mount(&srv)
            .await;

        let client = TraktClient::new(
            HttpClientFactory::new_default(),
            &srv.uri(),
            SecretString::from("cid-123".to_string()),
            None,
        )
        .unwrap();

        let page = client
            .fetch_chart(
                TraktMediaKind::Movie,
                TraktChartType::Trending,
                None,
                &TraktQueryFilters {
                    genres: Some("Action, Sci-Fi".to_string()),
                    years: Some("2020-2026".to_string()),
                    rating: Some("75".to_string()),
                    ..Default::default()
                },
                1,
                50,
            )
            .await
            .unwrap();
        assert_eq!(page.page_count, Some(3));
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].tmdb_id, Some(693134));
        assert_eq!(page.items[0].score, Some(84.0));

        let err = client.get_user_settings("bad-token").await.unwrap_err();
        let api_err = err.downcast_ref::<TraktApiError>().unwrap();
        assert!(api_err.is_unauthorized());
    }

    #[tokio::test]
    async fn sync_watchlist_uses_root_path_and_skips_season_and_episode_entries() {
        let srv = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/sync/watchlist"))
            .and(query_param("extended", "full"))
            .and(header("authorization", "Bearer tok-wl"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("x-pagination-page-count", "1")
                    .set_body_json(serde_json::json!([
                        {
                            "rank": 1,
                            "type": "movie",
                            "movie": { "title": "Arrival", "year": 2016, "ids": { "tmdb": 329865 } }
                        },
                        {
                            "rank": 2,
                            "type": "season",
                            "season": { "number": 1 },
                            "show": { "title": "Andor", "year": 2022, "ids": { "tmdb": 83867 } }
                        },
                        {
                            "rank": 3,
                            "type": "episode",
                            "episode": { "season": 1, "number": 1 },
                            "show": { "title": "Shogun", "year": 2024, "ids": { "tmdb": 126308 } }
                        },
                        {
                            "rank": 4,
                            "type": "show",
                            "show": { "title": "Silo", "year": 2023, "ids": { "tmdb": 125988 } }
                        }
                    ])),
            )
            .mount(&srv)
            .await;

        Mock::given(method("GET"))
            .and(path("/sync/watched/shows"))
            .and(query_param("extended", "noseasons"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "plays": 12,
                    "show": { "title": "Silo", "year": 2023, "ids": { "tmdb": 125988 } }
                }
            ])))
            .mount(&srv)
            .await;

        let client = TraktClient::new(
            HttpClientFactory::new_default(),
            &srv.uri(),
            SecretString::from("cid-123".to_string()),
            Some(SecretString::from("sec-456".to_string())),
        )
        .unwrap();

        let wl = client
            .fetch_sync_watchlist("tok-wl", None, 1, 100)
            .await
            .unwrap();
        assert_eq!(wl.raw_count, 4);
        assert_eq!(wl.items.len(), 2);
        assert_eq!(wl.items[0].tmdb_id, Some(329865));
        assert_eq!(wl.items[1].tmdb_id, Some(125988));

        let watched = client
            .fetch_user_feed(
                TraktUserFeed::Watched,
                None,
                TraktMediaKind::Show,
                Some("tok-wl"),
                1,
                50,
            )
            .await
            .unwrap();
        assert_eq!(watched.items.len(), 1);
        assert_eq!(watched.items[0].tmdb_id, Some(125988));
    }

    #[tokio::test]
    async fn device_poll_statuses_redaction_and_slug_validation() {
        let srv = MockServer::start().await;

        for (code, status) in [
            ("c-404", 404u16),
            ("c-409", 409),
            ("c-410", 410),
            ("c-418", 418),
            ("c-429", 429),
        ] {
            Mock::given(method("POST"))
                .and(path("/oauth/device/token"))
                .and(body_json(serde_json::json!({
                    "code": code,
                    "client_id": "cid-123",
                    "client_secret": "sec-456"
                })))
                .respond_with(ResponseTemplate::new(status))
                .mount(&srv)
                .await;
        }

        Mock::given(method("GET"))
            .and(path("/users/settings"))
            .respond_with(
                ResponseTemplate::new(403)
                    .set_body_string("denied Bearer super-secret-tok client_secret=shh-999"),
            )
            .mount(&srv)
            .await;

        let client = TraktClient::new(
            HttpClientFactory::new_default(),
            &srv.uri(),
            SecretString::from("cid-123".to_string()),
            Some(SecretString::from("sec-456".to_string())),
        )
        .unwrap();

        assert!(matches!(
            client.poll_device_token("c-404").await.unwrap(),
            TraktDevicePollResult::NotFound
        ));
        assert!(matches!(
            client.poll_device_token("c-409").await.unwrap(),
            TraktDevicePollResult::AlreadyUsed
        ));
        assert!(matches!(
            client.poll_device_token("c-410").await.unwrap(),
            TraktDevicePollResult::Expired
        ));
        assert!(matches!(
            client.poll_device_token("c-418").await.unwrap(),
            TraktDevicePollResult::Denied
        ));
        assert!(matches!(
            client.poll_device_token("c-429").await.unwrap(),
            TraktDevicePollResult::SlowDown
        ));

        let err = client.get_user_settings("tok").await.unwrap_err().to_string();
        assert!(!err.contains("super-secret-tok"));
        assert!(!err.contains("shh-999"));

        let dev_debug = format!(
            "{:?}",
            TraktDeviceCode {
                device_code: "very-secret-device-code".to_string(),
                user_code: "ABCD-1234".to_string(),
                verification_url: "https://trakt.tv/activate".to_string(),
                expires_in: 600,
                interval: 5,
            }
        );
        assert!(!dev_debug.contains("very-secret-device-code"));
        assert!(dev_debug.contains("[REDACTED]"));

        assert!(validate_trakt_slug_segment(".", "username").is_err());
        assert!(validate_trakt_slug_segment("..", "username").is_err());
    }
}
