//! TVDB v4 REST API client (`api4.thetvdb.com/v4`) supporting both direct JWT auth and keyless caching relays.
//!
//! Owns `TvdbClient` (auth/JWT lifecycle, `series_extended?meta=translations`, paginated
//! `series_episodes_in_language`, `search_series`, `find_series_by_remote_id`, and
//! `series_updates`). Does *not* own TMDB/TVMaze/anime metadata (`metadata/{tmdb,tvmaze,anime}`)
//! or catalog persistence (`marquee-core::catalog`).
//! Invariants: caps pagination (`MAX_EPISODE_PAGES`, `MAX_SERIES_EPISODES`), uses `HttpResilience`,
//! keeps tokens in `SecretString`, and refuses keyless mode against `api4.thetvdb.com` directly.

mod dto;
mod episodes;
pub mod lang;
mod search;
mod series;

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, SMALL_MAX_RESPONSE_BYTES, read_limited_json,
    redact_url_secrets, validate_base_url,
};
use crate::metadata::{ConditionalFetch, send_idempotent_post_with_resilience, send_with_resilience};
use crate::resilience::{ClassifiedHttpError, HttpResilience};

use self::dto::TvdbLoginResponse;

pub use self::dto::{
    TVDB_ARTWORK_BASE, TvdbEpisode, TvdbEpisodesFetch, TvdbPreferences, TvdbSearchResult,
    TvdbSeasonSummary, TvdbSeriesExtended, TvdbTestOutcome, TvdbUpdateRecord, TvdbUpdatesPage,
};
pub use self::lang::{bcp47_to_tvdb_lang, iso2_to_tvdb_country};

pub const DEFAULT_TVDB_BASE_URL: &str = "https://api4.thetvdb.com/v4";

const TVDB_TIMEOUT: Duration = Duration::from_secs(15);
const TVDB_LOGIN_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_EPISODE_PAGES: usize = 50;
const MAX_SERIES_EPISODES: usize = 25_000;
const MAX_UPDATES_PAGES: usize = 20;

const ARTWORK_TYPE_SERIES_BANNER: i32 = 1;
const ARTWORK_TYPE_SERIES_POSTER: i32 = 2;
const ARTWORK_TYPE_SERIES_BACKDROP: i32 = 3;
const ARTWORK_TYPE_SEASON_POSTER: i32 = 7;
const ARTWORK_TYPE_SERIES_CLEARLOGO: i32 = 23;

#[derive(Clone)]
enum TvdbAuth {
    Direct {
        api_key: SecretString,
        pin: Option<SecretString>,
        session_cache_key: String,
    },
    KeylessRelay {
        bearer_token: Option<SecretString>,
    },
}

/// Hardened TVDB v4 client supporting:
/// - Direct upstream JWT auth (24h instance-owned cache on `HttpClientFactory`, single-flight login lock, compare-and-invalidate 401 refresh), and
/// - Keyless caching-relay mode (skips `POST /login`, issues direct CDN-cacheable `GET` calls).
#[derive(Clone)]
pub struct TvdbClient {
    http: HttpClientFactory,
    resilience: HttpResilience,
    base_url: String,
    auth: TvdbAuth,
    preferences: TvdbPreferences,
}

impl std::fmt::Debug for TvdbClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mode = match &self.auth {
            TvdbAuth::KeylessRelay { .. } => "relay",
            TvdbAuth::Direct { pin: Some(_), .. } => "user_pin",
            TvdbAuth::Direct { pin: None, .. } => "project_key",
        };
        f.debug_struct("TvdbClient")
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("mode", &mode)
            .field("preferences", &self.preferences)
            .finish()
    }
}

impl TvdbClient {
    pub fn new(
        http: HttpClientFactory,
        base_url: impl AsRef<str>,
        api_key: impl Into<SecretString>,
        pin: Option<SecretString>,
    ) -> Result<Self> {
        let api_key = api_key.into();
        if api_key.expose_secret().trim().is_empty() {
            bail!("TVDB API key is required");
        }
        let clean_pin = pin.filter(|p| !p.expose_secret().trim().is_empty());
        let clean_base = validate_base_url(base_url.as_ref(), DEFAULT_TVDB_BASE_URL)?;
        let parsed_base = url::Url::parse(&clean_base).context("Invalid TVDB base URL")?;
        if !parsed_base.username().is_empty() || parsed_base.password().is_some() {
            bail!("TVDB base URL must not contain embedded username or password credentials");
        }

        let mut hasher = Sha256::new();
        hasher.update(api_key.expose_secret().trim().as_bytes());
        hasher.update(b"\0");
        if let Some(p) = &clean_pin {
            hasher.update(p.expose_secret().trim().as_bytes());
        }
        let session_cache_key = format!("tvdb:{clean_base}:{}", hex::encode(hasher.finalize()));

        Ok(Self {
            http,
            resilience: HttpResilience::new(),
            base_url: clean_base,
            auth: TvdbAuth::Direct {
                api_key,
                pin: clean_pin,
                session_cache_key,
            },
            preferences: TvdbPreferences::default(),
        })
    }

    /// Creates a keyless `TvdbClient` targeting a caching metadata relay (e.g. `marquee-tmdb-relay` `/v4`).
    ///
    /// Refuses direct `api4.thetvdb.com` URLs because upstream TVDB v4 requires `POST /login` JWT auth.
    pub fn new_relay(
        http: HttpClientFactory,
        relay_base_url: impl AsRef<str>,
        preferences: TvdbPreferences,
    ) -> Result<Self> {
        let clean_base = super::validate_relay_base_url(
            relay_base_url.as_ref(),
            "TVDB",
            "api4.thetvdb.com",
            DEFAULT_TVDB_BASE_URL,
        )?;

        Ok(Self {
            http,
            resilience: HttpResilience::new(),
            base_url: clean_base,
            auth: TvdbAuth::KeylessRelay { bearer_token: None },
            preferences,
        })
    }

    /// Attaches an optional static Bearer token (`RELAY_AUTH_TOKEN`) for private self-hosted
    /// metadata relays. Ignored in direct TVDB API-key mode; never sends credentials to public
    /// relays when `None`, and never calls `POST /login`.
    pub fn with_relay_bearer_token(mut self, token: Option<SecretString>) -> Self {
        let clean = token.filter(|t| !t.expose_secret().trim().is_empty());
        if let TvdbAuth::KeylessRelay {
            ref mut bearer_token,
        } = self.auth
        {
            *bearer_token = clean;
        }
        self
    }

    pub fn with_resilience(mut self, resilience: HttpResilience) -> Self {
        self.resilience = resilience;
        self
    }

    pub fn with_preferences(mut self, preferences: TvdbPreferences) -> Self {
        self.preferences = preferences;
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn preferences(&self) -> &TvdbPreferences {
        &self.preferences
    }

    pub fn is_relay(&self) -> bool {
        matches!(self.auth, TvdbAuth::KeylessRelay { .. })
    }

    fn provider_label(&self) -> &'static str {
        if self.is_relay() {
            "tvdb_relay"
        } else {
            "tvdb"
        }
    }

    async fn login_locked(
        &self,
        api_key: &SecretString,
        pin: &Option<SecretString>,
        session_cache_key: &str,
    ) -> Result<(String, u64)> {
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let url = format!("{}/login", self.base_url);
        let key = api_key.expose_secret().trim();
        let body = match pin {
            Some(p) => serde_json::json!({
                "apikey": key,
                "pin": p.expose_secret().trim(),
            }),
            None => serde_json::json!({ "apikey": key }),
        };

        let started = Instant::now();
        let res = send_idempotent_post_with_resilience(&self.resilience, "tvdb", || {
            client
                .post(&url)
                .header(reqwest::header::ACCEPT, "application/json")
                .timeout(TVDB_LOGIN_TIMEOUT)
                .json(&body)
        })
        .await
        .context("TVDB v4 login request failed")?;
        let latency_ms = started.elapsed().as_millis() as u64;

        if !res.status().is_success() {
            let status = res.status();
            return Err(ClassifiedHttpError::from_status_and_headers(
                status,
                res.headers(),
                format!("TVDB v4 returned HTTP {status}"),
            )
            .into());
        }

        let parsed: TvdbLoginResponse = read_limited_json(res, SMALL_MAX_RESPONSE_BYTES)
            .await
            .context("Invalid TVDB v4 login JSON")?;
        let token = parsed
            .data
            .and_then(|d| d.token)
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .context("TVDB v4 login succeeded without returning a JWT token")?;

        self.http
            .cached_long_session_put(session_cache_key.to_string(), token.clone())
            .await;

        Ok((token, latency_ms))
    }

    async fn direct_token(
        &self,
        api_key: &SecretString,
        pin: &Option<SecretString>,
        session_cache_key: &str,
    ) -> Result<String> {
        if let Some(cached) = self.http.cached_long_session_get(session_cache_key).await {
            return Ok(cached);
        }
        let lock = self.http.long_session_lock(session_cache_key).await;
        let _guard = lock.lock().await;
        if let Some(cached) = self.http.cached_long_session_get(session_cache_key).await {
            return Ok(cached);
        }
        Ok(self.login_locked(api_key, pin, session_cache_key).await?.0)
    }

    async fn parse_conditional_response<T: DeserializeOwned>(
        res: reqwest::Response,
        path: &str,
    ) -> Result<Option<ConditionalFetch<T>>> {
        if res.status() == StatusCode::NOT_MODIFIED {
            return Ok(Some(ConditionalFetch::NotModified));
        }
        if res.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !res.status().is_success() {
            let status = res.status();
            return Err(ClassifiedHttpError::from_status_and_headers(
                status,
                res.headers(),
                format!("TVDB v4 {path} returned HTTP {status}"),
            )
            .into());
        }
        let etag = super::extract_etag_header(res.headers());
        let parsed: T = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .with_context(|| format!("Invalid TVDB v4 JSON from {path}"))?;
        Ok(Some(ConditionalFetch::Modified {
            value: parsed,
            etag,
        }))
    }

    pub(super) async fn authorized_get_conditional<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
        if_none_match: Option<&str>,
    ) -> Result<Option<ConditionalFetch<T>>> {
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let url = format!("{}{}", self.base_url, path);
        let mut sorted_query: Vec<(&str, &str)> =
            query.iter().map(|(k, v)| (*k, v.as_str())).collect();
        sorted_query.sort_by(|a, b| a.0.cmp(b.0).then_with(|| a.1.cmp(b.1)));
        let clean_etag = if_none_match.map(str::trim).filter(|s| !s.is_empty());

        match &self.auth {
            TvdbAuth::KeylessRelay { bearer_token } => {
                let relay_bearer = bearer_token
                    .as_ref()
                    .map(|s| super::strip_bearer_prefix(s.expose_secret()));
                let res = send_with_resilience(&self.resilience, "tvdb_relay", || {
                    let mut req = client
                        .get(&url)
                        .header(reqwest::header::ACCEPT, "application/json")
                        .timeout(TVDB_TIMEOUT);
                    if let Some(tok) = relay_bearer {
                        req = req.bearer_auth(tok);
                    }
                    if !sorted_query.is_empty() {
                        req = req.query(&sorted_query);
                    }
                    if let Some(etag) = clean_etag {
                        req = req.header(reqwest::header::IF_NONE_MATCH, etag);
                    }
                    req
                })
                .await
                .context("TVDB v4 relay request failed")?;
                Self::parse_conditional_response(res, path).await
            }
            TvdbAuth::Direct {
                api_key,
                pin,
                session_cache_key,
            } => {
                let mut attempt = 0u8;
                loop {
                    let token = self.direct_token(api_key, pin, session_cache_key).await?;
                    let res = send_idempotent_post_with_resilience(&self.resilience, "tvdb", || {
                        let mut req = client
                            .get(&url)
                            .header(reqwest::header::ACCEPT, "application/json")
                            .bearer_auth(&token)
                            .timeout(TVDB_TIMEOUT);
                        if !sorted_query.is_empty() {
                            req = req.query(&sorted_query);
                        }
                        if let Some(etag) = clean_etag {
                            req = req.header(reqwest::header::IF_NONE_MATCH, etag);
                        }
                        req
                    })
                    .await
                    .context("TVDB v4 API request failed")?;

                    if res.status() == StatusCode::UNAUTHORIZED && attempt == 0 {
                        drop(res);
                        let lock = self.http.long_session_lock(session_cache_key).await;
                        let _guard = lock.lock().await;
                        self.http
                            .cached_long_session_invalidate_if_matches(session_cache_key, &token)
                            .await;
                        attempt += 1;
                        continue;
                    }
                    return Self::parse_conditional_response(res, path).await;
                }
            }
        }
    }

    pub(super) async fn authorized_get<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<Option<T>> {
        match self.authorized_get_conditional(path, query, None).await? {
            None => Ok(None),
            Some(ConditionalFetch::Modified { value, .. }) => Ok(Some(value)),
            Some(ConditionalFetch::NotModified) => {
                bail!("TVDB v4 {path} returned unexpected 304 Not Modified without If-None-Match")
            }
        }
    }

    /// Verify TVDB v4 connectivity (`GET /languages` in relay mode, `POST /login` in direct mode).
    pub async fn test_connection(&self) -> Result<TvdbTestOutcome> {
        match &self.auth {
            TvdbAuth::KeylessRelay { bearer_token } => {
                let client = self.http.get_or_build_no_redirects(false, None).await?;
                let url = format!("{}/languages", self.base_url);
                let relay_bearer = bearer_token
                    .as_ref()
                    .map(|s| super::strip_bearer_prefix(s.expose_secret()));
                let started = Instant::now();
                let res = send_with_resilience(&self.resilience, self.provider_label(), || {
                    let mut req = client
                        .get(&url)
                        .header(reqwest::header::ACCEPT, "application/json")
                        .timeout(TVDB_LOGIN_TIMEOUT);
                    if let Some(tok) = relay_bearer {
                        req = req.bearer_auth(tok);
                    }
                    req
                })
                .await
                .context("TVDB v4 relay connection test failed")?;
                let latency_ms = started.elapsed().as_millis() as u64;
                if !res.status().is_success() {
                    let status = res.status();
                    return Err(ClassifiedHttpError::from_status_and_headers(
                        status,
                        res.headers(),
                        format!("TVDB v4 relay returned HTTP {status}"),
                    )
                    .into());
                }
                let body: serde_json::Value =
                    read_limited_json(res, SMALL_MAX_RESPONSE_BYTES)
                        .await
                        .context("TVDB v4 relay /languages returned invalid JSON")?;
                if body
                    .get("status")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|s| s.eq_ignore_ascii_case("failure"))
                {
                    let msg = body
                        .get("message")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("relay returned status=failure");
                    bail!("TVDB v4 relay connection test failed: {msg}");
                }
                Ok(TvdbTestOutcome {
                    ok: true,
                    mode: "relay".to_string(),
                    latency_ms,
                })
            }
            TvdbAuth::Direct {
                api_key,
                pin,
                session_cache_key,
            } => {
                // Serialize through the shared login lock without evicting a working cached JWT
                // prior to `/login` succeeding (so transient network errors don't break live traffic).
                let lock = self.http.long_session_lock(session_cache_key).await;
                let _guard = lock.lock().await;
                let (_token, latency_ms) =
                    self.login_locked(api_key, pin, session_cache_key).await?;
                Ok(TvdbTestOutcome {
                    ok: true,
                    mode: if pin.is_some() {
                        "user_pin".to_string()
                    } else {
                        "project_key".to_string()
                    },
                    latency_ms,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests;
