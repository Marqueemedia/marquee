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
use crate::metadata::{ConditionalFetch, send_with_resilience};
use crate::resilience::HttpResilience;

use self::dto::TvdbLoginResponse;

pub use self::dto::{
    TVDB_ARTWORK_BASE, TvdbEpisode, TvdbPreferences, TvdbSearchResult, TvdbSeasonSummary,
    TvdbSeriesExtended, TvdbTestOutcome, TvdbUpdateRecord,
};
pub use self::lang::{bcp47_to_tvdb_lang, iso2_to_tvdb_country};

pub const DEFAULT_TVDB_BASE_URL: &str = "https://api4.thetvdb.com/v4";

const TVDB_TIMEOUT: Duration = Duration::from_secs(15);
const TVDB_LOGIN_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_EPISODE_PAGES: usize = 50;
const MAX_SERIES_EPISODES: usize = 25_000;
const MAX_UPDATES_PAGES: usize = 20;

const ARTWORK_TYPE_SERIES_POSTER: i32 = 2;
const ARTWORK_TYPE_SERIES_BACKDROP: i32 = 3;
const ARTWORK_TYPE_SEASON_POSTER: i32 = 7;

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
        let res = send_with_resilience(&self.resilience, "tvdb", || {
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
            bail!("TVDB v4 returned HTTP {}", res.status());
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
            bail!("TVDB v4 {} returned HTTP {}", path, res.status());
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
                    let res = send_with_resilience(&self.resilience, "tvdb", || {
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
                let relay_bearer = bearer_token.as_ref().map(|s| {
                    let t = s.expose_secret().trim();
                    let b = t.as_bytes();
                    if b.len() > 7 && b[..7].eq_ignore_ascii_case(b"bearer ") {
                        t[7..].trim()
                    } else {
                        t
                    }
                });
                let started = Instant::now();
                let res = send_with_resilience(&self.resilience, "tvdb", || {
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
                    bail!("TVDB v4 relay returned HTTP {}", res.status());
                }
                let _: serde_json::Value =
                    read_limited_json(res, SMALL_MAX_RESPONSE_BYTES)
                        .await
                        .context("TVDB v4 relay /languages returned invalid JSON")?;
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
mod tests {
    use super::*;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn series_episodes_in_language_uses_lang_path_and_falls_back_on_404() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/login"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": { "token": "jwt-test-token" }
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/series/100/episodes/default/eng"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "episodes": [{
                        "id": 1001,
                        "name": "The Journey's End",
                        "aired": "2023-09-29",
                        "runtime": 25,
                        "seasonNumber": 1,
                        "number": 1,
                        "absoluteNumber": 1
                    }]
                },
                "links": { "next": null }
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/series/200/episodes/default/eng"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/series/200/episodes/default"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "episodes": [{
                        "id": 2001,
                        "name": "Fallback Native Title",
                        "aired": "2024-01-01",
                        "seasonNumber": 1,
                        "number": 1
                    }]
                },
                "links": { "next": null }
            })))
            .mount(&server)
            .await;

        let client = TvdbClient::new(
            HttpClientFactory::new_default(),
            server.uri(),
            "tvdb-api-key",
            None,
        )
        .unwrap();

        let eng_eps = client
            .series_episodes_in_language(100, "default", Some("eng"))
            .await
            .unwrap();
        assert_eq!(eng_eps.len(), 1);
        assert_eq!(eng_eps[0].title.as_deref(), Some("The Journey's End"));

        let fallback_eps = client
            .series_episodes_in_language(200, "default", Some("eng"))
            .await
            .unwrap();
        assert_eq!(fallback_eps.len(), 1);
        assert_eq!(
            fallback_eps[0].title.as_deref(),
            Some("Fallback Native Title")
        );
    }

    #[tokio::test]
    async fn keyless_relay_skips_login_and_parses_rich_extended_search_and_updates() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/languages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "id": "eng", "name": "English" }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/series/424536/extended"))
            .and(query_param("meta", "translations"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "id": 424536,
                    "name": "葬送のフリーレン",
                    "overview": "Japanese overview",
                    "firstAired": "2023-09-29",
                    "averageRuntime": 24,
                    "originalLanguage": "jpn",
                    "originalCountry": "jpn",
                    "image": "/banners/v4/series/424536/posters/default.jpg",
                    "status": { "name": "Continuing" },
                    "latestNetwork": { "name": "Nippon TV" },
                    "airsDays": { "friday": true },
                    "airsTime": "23:00",
                    "genres": [{ "name": "Animation" }, { "name": "Fantasy" }],
                    "contentRatings": [
                        { "name": "TV-14", "country": "usa" },
                        { "name": "12", "country": "deu" }
                    ],
                    "translations": {
                        "nameTranslations": [
                            { "language": "eng", "name": "Frieren: Beyond Journey's End", "isPrimary": true },
                            { "language": "deu", "name": "Frieren – Nach dem Ende der Reise" }
                        ],
                        "overviewTranslations": [
                            { "language": "eng", "overview": "An elf mage reflects on mortality." }
                        ]
                    },
                    "artworks": [
                        { "type": 2, "language": "eng", "score": 100.0, "image": "https://artworks.thetvdb.com/posters/eng.jpg" },
                        { "type": 3, "language": null, "score": 95.0, "image": "/banners/fanart/bg.jpg" },
                        { "type": 7, "seasonId": 7001, "language": "eng", "score": 80.0, "image": "https://artworks.thetvdb.com/seasons/s1.jpg" }
                    ],
                    "remoteIds": [
                        { "id": "tt22248376", "type": 2, "sourceName": "IMDB" },
                        { "id": "209867", "type": 12, "sourceName": "TheMovieDB.com" }
                    ],
                    "seasons": [
                        { "id": 7001, "number": 1, "name": "Season 1", "type": { "type": "official" } }
                    ]
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/search"))
            .and(query_param("query", "frieren"))
            .and(query_param("type", "series"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "tvdb_id": "424536",
                    "name": "葬送のフリーレン",
                    "translations": { "eng": "Frieren: Beyond Journey's End" },
                    "overviews": { "eng": "An elf mage reflects." },
                    "year": "2023",
                    "image_url": "https://artworks.thetvdb.com/posters/eng.jpg",
                    "remote_ids": [{ "id": "tt22248376", "type": 2, "sourceName": "IMDB" }]
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/search/remoteid/tt22248376"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "series": { "id": 424536, "name": "Frieren", "firstAired": "2023-09-29" } }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/updates"))
            .and(query_param("since", "1700000000"))
            .and(query_param("type", "series"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "entityType": "series", "recordId": 424536, "method": "update", "timeStamp": 1700000500 }],
                "links": { "next": null }
            })))
            .expect(1)
            .mount(&server)
            .await;

        // Keyless relay refuses direct api4.thetvdb.com.
        assert!(
            TvdbClient::new_relay(
                HttpClientFactory::new_default(),
                DEFAULT_TVDB_BASE_URL,
                TvdbPreferences::default(),
            )
            .is_err()
        );

        let relay = TvdbClient::new_relay(
            HttpClientFactory::new_default(),
            server.uri(),
            TvdbPreferences::default(),
        )
        .unwrap();
        assert!(relay.is_relay());

        let test = relay.test_connection().await.unwrap();
        assert_eq!(test.mode, "relay");

        let ext = relay.series_extended(424536).await.unwrap().unwrap();
        assert_eq!(ext.name, "Frieren: Beyond Journey's End");
        assert_eq!(ext.original_name.as_deref(), Some("葬送のフリーレン"));
        assert_eq!(
            ext.overview.as_deref(),
            Some("An elf mage reflects on mortality.")
        );
        assert_eq!(ext.network_name.as_deref(), Some("Nippon TV"));
        assert_eq!(ext.runtime_mins, Some(24));
        assert_eq!(ext.content_rating.as_deref(), Some("TV-14"));
        assert_eq!(ext.genres, vec!["Animation", "Fantasy"]);
        assert_eq!(ext.airs_days, vec!["friday"]);
        assert_eq!(ext.airs_time.as_deref(), Some("23:00"));
        assert_eq!(
            ext.poster_url.as_deref(),
            Some("https://artworks.thetvdb.com/posters/eng.jpg")
        );
        assert_eq!(
            ext.backdrop_url.as_deref(),
            Some("https://artworks.thetvdb.com/banners/fanart/bg.jpg")
        );
        assert_eq!(ext.imdb_id.as_deref(), Some("tt22248376"));
        assert_eq!(ext.tmdb_id, Some(209867));
        assert_eq!(ext.seasons.len(), 1);
        assert_eq!(
            ext.seasons[0].poster_url.as_deref(),
            Some("https://artworks.thetvdb.com/seasons/s1.jpg")
        );

        let hits = relay.search_series("Frieren", None).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].tvdb_id, 424536);
        assert_eq!(hits[0].name, "Frieren: Beyond Journey's End");

        let by_imdb = relay
            .find_series_by_remote_id("tt22248376")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(by_imdb.tvdb_id, 424536);

        let updates = relay.series_updates(1_700_000_000, 2).await.unwrap();
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].record_id, 424536);
        assert_eq!(ext.status.as_deref(), Some("continuing"));
    }

    #[tokio::test]
    async fn canonicalizes_tvdb_query_order_lowercase_search_gzip_and_episode_updates() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/search"))
            .and(query_param("query", "breaking bad"))
            .and(query_param("type", "series"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "tvdb_id": "81189", "name": "Breaking Bad" }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/updates"))
            .and(query_param("page", "0"))
            .and(query_param("since", "1700000400"))
            .and(query_param("type", "episodes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "entityType": "episodes",
                    "recordId": 99901,
                    "seriesId": 81189,
                    "methodInt": 1,
                    "timeStamp": 1700000500
                }],
                "links": { "next": null }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let relay = TvdbClient::new_relay(
            HttpClientFactory::new_default(),
            server.uri(),
            TvdbPreferences::default(),
        )
        .unwrap();

        let hits = relay
            .search_series("  Breaking   Bad  ", None)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);

        let ep_updates = relay.episode_updates(1_700_000_400, 2).await.unwrap();
        assert_eq!(ep_updates.len(), 1);
        assert_eq!(ep_updates[0].record_id, 99901);
        assert_eq!(ep_updates[0].series_id, Some(81189));
        assert_eq!(ep_updates[0].method, "create");

        let received = server.received_requests().await.unwrap();
        let search_req = received.iter().find(|r| r.url.path() == "/search").unwrap();
        assert_eq!(
            search_req.url.query(),
            Some("query=breaking+bad&type=series")
        );
        assert!(
            search_req
                .headers
                .get("accept-encoding")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.contains("gzip"))
        );

        let updates_req = received
            .iter()
            .find(|r| r.url.path() == "/updates")
            .unwrap();
        assert_eq!(
            updates_req.url.query(),
            Some("page=0&since=1700000400&type=episodes")
        );
    }

    #[tokio::test]
    async fn partial_episode_translations_backfill_missing_titles_and_default_season_type_and_remote_ids_work()
     {
        use wiremock::matchers::header;

        let server = MockServer::start().await;

        // 1. Partially-translated episodes: ep 1 has English title, ep 2 has null name/overview.
        Mock::given(method("GET"))
            .and(path("/series/500/episodes/default/eng"))
            .and(header("accept", "application/json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "episodes": [
                        { "id": 5001, "name": "English Ep 1", "overview": "Eng overview 1", "seasonNumber": 1, "number": 1 },
                        { "id": 5002, "name": null, "overview": null, "seasonNumber": 1, "number": 2 }
                    ]
                },
                "links": { "next": null }
            })))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/series/500/episodes/default"))
            .and(header("accept", "application/json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "episodes": [
                        { "id": 5001, "name": "Native Ep 1", "overview": "Native overview 1", "seasonNumber": 1, "number": 1 },
                        { "id": 5002, "name": "Native Ep 2", "overview": "Native overview 2", "seasonNumber": 1, "number": 2 }
                    ]
                },
                "links": { "next": null }
            })))
            .expect(1)
            .mount(&server)
            .await;

        // 2. defaultSeasonType (id=3) overrides "official" season filtering, status normalizes
        //    "Upcoming" -> "announced", and nameTranslations[].aliases are captured.
        Mock::given(method("GET"))
            .and(path("/series/500/extended"))
            .and(query_param("meta", "translations"))
            .and(header("accept", "application/json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "id": 500,
                    "name": "Default Type Show",
                    "status": { "name": "Upcoming" },
                    "defaultSeasonType": 3,
                    "translations": {
                        "nameTranslations": [
                            { "language": "eng", "name": "Default Type Show", "isPrimary": true, "aliases": ["Nested Translation Alias"] }
                        ],
                        "overviewTranslations": []
                    },
                    "seasons": [
                        { "id": 10, "number": 1, "name": "Official S1", "type": { "id": 1, "type": "official" } },
                        { "id": 30, "number": 1, "name": "DVD Default S1", "type": { "id": 3, "type": "dvd" } }
                    ]
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        // 3. Multiple colliding numeric remoteid candidates are all returned (deduped).
        Mock::given(method("GET"))
            .and(path("/search/remoteid/1396"))
            .and(header("accept", "application/json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [
                    { "series": { "id": 99999, "name": "Wrong TVMaze Collision", "status": { "name": "Ended" } } },
                    { "series": { "id": 81189, "name": "Breaking Bad", "status": { "name": "Ended" } } }
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let relay = TvdbClient::new_relay(
            HttpClientFactory::new_default(),
            server.uri(),
            TvdbPreferences::default(),
        )
        .unwrap();

        let eps = relay
            .series_episodes_in_language(500, "default", Some("eng"))
            .await
            .unwrap();
        assert_eq!(eps.len(), 2);
        assert_eq!(eps[0].title.as_deref(), Some("English Ep 1"));
        assert_eq!(eps[0].overview.as_deref(), Some("Eng overview 1"));
        assert_eq!(eps[1].title.as_deref(), Some("Native Ep 2"));
        assert_eq!(eps[1].overview.as_deref(), Some("Native overview 2"));

        let ext = relay.series_extended(500).await.unwrap().unwrap();
        assert_eq!(ext.status.as_deref(), Some("announced"));
        assert_eq!(ext.seasons.len(), 1);
        assert_eq!(ext.seasons[0].name.as_deref(), Some("DVD Default S1"));
        assert!(ext.aliases.iter().any(|a| a == "Nested Translation Alias"));

        let matches = relay.find_all_series_by_remote_id("1396").await.unwrap();
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].tvdb_id, 99999);
        assert_eq!(matches[0].status.as_deref(), Some("ended"));
        assert_eq!(matches[1].tvdb_id, 81189);

        // prefer_english_titles=false with en-US yields None for episode translation route.
        let native_prefs = TvdbPreferences {
            language: "en-US".to_string(),
            region: "US".to_string(),
            prefer_english_titles: false,
        };
        assert_eq!(native_prefs.preferred_tvdb_episode_lang(), None);
        let de_prefs = TvdbPreferences {
            language: "de-DE".to_string(),
            region: "DE".to_string(),
            prefer_english_titles: false,
        };
        assert_eq!(de_prefs.preferred_tvdb_episode_lang(), Some("deu"));
    }

    #[tokio::test]
    async fn conditional_etag_revalidation_and_private_relay_bearer_token() {
        use wiremock::matchers::header;

        let server = MockServer::start().await;

        // 1. Private relay test_connection uses GET /languages with static Bearer token (never POST /login).
        Mock::given(method("GET"))
            .and(path("/languages"))
            .and(header("authorization", "Bearer priv-relay-secret"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": "success",
                "data": [{ "id": "eng", "name": "English" }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        // 2. Series extended 304 when matching If-None-Match is sent, else 200 with weak ETag.
        Mock::given(method("GET"))
            .and(path("/series/81189/extended"))
            .and(query_param("meta", "translations"))
            .and(header("authorization", "Bearer priv-relay-secret"))
            .and(header("if-none-match", "W/\"ext-v1\""))
            .respond_with(ResponseTemplate::new(304))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/series/81189/extended"))
            .and(query_param("meta", "translations"))
            .and(header("authorization", "Bearer priv-relay-secret"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("etag", "W/\"ext-v1\"")
                    .set_body_json(serde_json::json!({
                        "status": "success",
                        "data": {
                            "id": 81189,
                            "name": "Breaking Bad",
                            "status": { "name": "Ended" }
                        }
                    })),
            )
            .expect(1)
            .mount(&server)
            .await;

        // 3. Episodes 304 when matching If-None-Match is sent, else 200 with weak ETag.
        Mock::given(method("GET"))
            .and(path("/series/81189/episodes/default"))
            .and(query_param("page", "0"))
            .and(header("authorization", "Bearer priv-relay-secret"))
            .and(header("if-none-match", "W/\"eps-v1\""))
            .respond_with(ResponseTemplate::new(304))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/series/81189/episodes/default"))
            .and(query_param("page", "0"))
            .and(header("authorization", "Bearer priv-relay-secret"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("etag", "W/\"eps-v1\"")
                    .set_body_json(serde_json::json!({
                        "status": "success",
                        "data": {
                            "episodes": [
                                { "id": 1, "name": "Pilot", "seasonNumber": 1, "number": 1 }
                            ]
                        },
                        "links": { "next": null }
                    })),
            )
            .expect(1)
            .mount(&server)
            .await;

        let relay = TvdbClient::new_relay(
            HttpClientFactory::new_default(),
            server.uri(),
            TvdbPreferences::default(),
        )
        .unwrap()
        .with_relay_bearer_token(Some(SecretString::from("priv-relay-secret".to_string())));

        let outcome = relay.test_connection().await.unwrap();
        assert_eq!(outcome.mode, "relay");

        let ext_first = relay
            .series_extended_conditional(81189, None)
            .await
            .unwrap()
            .unwrap();
        let ext_etag = match ext_first {
            ConditionalFetch::Modified { value, etag } => {
                assert_eq!(value.name, "Breaking Bad");
                etag.expect("ext etag should be returned")
            }
            ConditionalFetch::NotModified => panic!("expected 200 on first ext fetch"),
        };
        assert_eq!(ext_etag, "W/\"ext-v1\"");

        let ext_second = relay
            .series_extended_conditional(81189, Some(&ext_etag))
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(ext_second, ConditionalFetch::NotModified));

        let eps_first = relay
            .series_episodes_in_language_conditional(81189, "default", None, None)
            .await
            .unwrap();
        let eps_etag = match eps_first {
            ConditionalFetch::Modified { value, etag } => {
                assert_eq!(value.len(), 1);
                etag.expect("single-page eps etag should be returned")
            }
            ConditionalFetch::NotModified => panic!("expected 200 on first eps fetch"),
        };
        assert_eq!(eps_etag, "W/\"eps-v1\"");

        let eps_second = relay
            .series_episodes_in_language_conditional(81189, "default", None, Some(&eps_etag))
            .await
            .unwrap();
        assert!(matches!(eps_second, ConditionalFetch::NotModified));

        // Verify POST /login was never called in private relay mode.
        let received = server.received_requests().await.unwrap();
        assert!(
            received.iter().all(|r| r.url.path() != "/login"),
            "relay mode must never call POST /login"
        );
    }
}
