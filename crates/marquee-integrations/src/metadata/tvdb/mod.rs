//! TVDB v4 REST API client (`api4.thetvdb.com/v4`) supporting both direct JWT auth and keyless caching relays.
//!
//! Owns `TvdbClient` (auth/JWT lifecycle, `series_extended?meta=translations`, paginated
//! `series_episodes_in_language`, `search_series`, `find_series_by_remote_id`, and
//! `series_updates`). Does *not* own TMDB/TVMaze/anime metadata (`metadata/{tmdb,tvmaze,anime}`)
//! or catalog persistence (`marquee-core::catalog`).
//! Invariants: caps pagination (`MAX_EPISODE_PAGES`, `MAX_SERIES_EPISODES`), uses `HttpResilience`,
//! keeps tokens in `SecretString`, and refuses keyless mode against `api4.thetvdb.com` directly.

mod dto;
pub mod lang;

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, SMALL_MAX_RESPONSE_BYTES, read_limited_json,
    redact_url_secrets, same_url_origin, validate_base_url,
};
use crate::metadata::{ConditionalFetch, send_with_resilience};
use crate::resilience::HttpResilience;

use self::dto::{
    TvdbArtworkRaw, TvdbEpisodesResponse, TvdbLoginResponse, TvdbRemoteIdSearchResponse,
    TvdbSearchResponse, TvdbSeriesExtendedResponse, TvdbUpdatesResponse, TvdbYearRaw,
    extract_remote_ids, normalize_tvdb_image_url,
};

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
        let raw = relay_base_url.as_ref().trim();
        if raw.is_empty() {
            bail!("TVDB relay base URL is required for keyless relay mode");
        }
        let clean_base = validate_base_url(raw, raw)?;
        let parsed_base = url::Url::parse(&clean_base).context("Invalid TVDB relay base URL")?;
        if !parsed_base.username().is_empty() || parsed_base.password().is_some() {
            bail!("TVDB relay base URL must not contain embedded credentials");
        }
        let host_is_official_tvdb = parsed_base
            .host_str()
            .is_some_and(|h| h.trim_end_matches('.').eq_ignore_ascii_case("api4.thetvdb.com"));
        if host_is_official_tvdb || same_url_origin(&clean_base, DEFAULT_TVDB_BASE_URL) {
            bail!("Keyless relay mode cannot target api4.thetvdb.com directly; provide an API key");
        }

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

    async fn authorized_get_conditional<T: DeserializeOwned>(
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
                let relay_bearer = bearer_token.as_ref().map(|s| {
                    let t = s.expose_secret().trim();
                    let b = t.as_bytes();
                    if b.len() > 7 && b[..7].eq_ignore_ascii_case(b"bearer ") {
                        t[7..].trim()
                    } else {
                        t
                    }
                });
                let res = send_with_resilience(&self.resilience, "tvdb", || {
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

                if res.status() == StatusCode::NOT_MODIFIED {
                    return Ok(Some(ConditionalFetch::NotModified));
                }
                if res.status() == StatusCode::NOT_FOUND {
                    return Ok(None);
                }
                if !res.status().is_success() {
                    bail!("TVDB v4 {} returned HTTP {}", path, res.status());
                }
                let etag = res
                    .headers()
                    .get(reqwest::header::ETAG)
                    .and_then(|v| v.to_str().ok())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let parsed: T = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
                    .await
                    .with_context(|| format!("Invalid TVDB v4 JSON from {path}"))?;
                Ok(Some(ConditionalFetch::Modified {
                    value: parsed,
                    etag,
                }))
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
                    if res.status() == StatusCode::NOT_MODIFIED {
                        return Ok(Some(ConditionalFetch::NotModified));
                    }
                    if res.status() == StatusCode::NOT_FOUND {
                        return Ok(None);
                    }
                    if !res.status().is_success() {
                        bail!("TVDB v4 {} returned HTTP {}", path, res.status());
                    }

                    let etag = res
                        .headers()
                        .get(reqwest::header::ETAG)
                        .and_then(|v| v.to_str().ok())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let parsed: T = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
                        .await
                        .with_context(|| format!("Invalid TVDB v4 JSON from {path}"))?;
                    return Ok(Some(ConditionalFetch::Modified {
                        value: parsed,
                        etag,
                    }));
                }
            }
        }
    }

    async fn authorized_get<T: DeserializeOwned>(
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
                let _: serde_json::Value = read_limited_json(res, SMALL_MAX_RESPONSE_BYTES)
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
                let (_token, latency_ms) = self
                    .login_locked(api_key, pin, session_cache_key)
                    .await?;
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

    /// Fetches rich series metadata (`GET /series/{tvdb_id}/extended?meta=translations`),
    /// resolving localized title/overview, artwork (poster/backdrop/season posters), genres,
    /// network, content rating, broadcast schedule, aliases, and IMDb/TMDB remote IDs.
    pub async fn series_extended(&self, tvdb_id: i32) -> Result<Option<TvdbSeriesExtended>> {
        match self.series_extended_conditional(tvdb_id, None).await? {
            None => Ok(None),
            Some(ConditionalFetch::Modified { value, .. }) => Ok(Some(value)),
            Some(ConditionalFetch::NotModified) => {
                bail!("TVDB v4 /series/{tvdb_id}/extended returned unexpected 304 Not Modified")
            }
        }
    }

    /// Conditionally fetches rich series metadata with optional `If-None-Match` (`ETag`) revalidation.
    pub async fn series_extended_conditional(
        &self,
        tvdb_id: i32,
        if_none_match: Option<&str>,
    ) -> Result<Option<ConditionalFetch<TvdbSeriesExtended>>> {
        if tvdb_id <= 0 {
            return Ok(None);
        }
        let path = format!("/series/{tvdb_id}/extended");
        let query = [("meta", "translations".to_string())];
        let Some(fetched): Option<ConditionalFetch<TvdbSeriesExtendedResponse>> =
            self.authorized_get_conditional(&path, &query, if_none_match).await?
        else {
            return Ok(None);
        };
        let ConditionalFetch::Modified { value: resp, etag } = fetched else {
            return Ok(Some(ConditionalFetch::NotModified));
        };
        let Some(raw) = resp.data else {
            return Ok(None);
        };

        let pref_lang = self.preferences.preferred_tvdb_lang();
        let pref_country = self.preferences.preferred_tvdb_country();
        let (imdb_id, tmdb_id) = extract_remote_ids(&raw.remote_ids);

        let original_name = raw
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        // Pick localized name & overview from `translations` when present.
        let mut localized_name: Option<String> = None;
        let mut localized_overview: Option<String> = None;
        let mut translation_aliases: Vec<String> = Vec::new();
        if let Some(tr) = &raw.translations {
            let target_langs: Vec<&str> = match pref_lang {
                Some("eng") => {
                    if self.preferences.prefer_english_titles {
                        vec!["eng"]
                    } else {
                        vec![]
                    }
                }
                Some(l) => {
                    if self.preferences.prefer_english_titles {
                        vec![l, "eng"]
                    } else {
                        vec![l]
                    }
                }
                None => {
                    if self.preferences.prefer_english_titles {
                        vec!["eng"]
                    } else {
                        vec![]
                    }
                }
            };
            for target in &target_langs {
                if localized_name.is_none() {
                    localized_name = tr
                        .name_translations
                        .iter()
                        .filter(|n| {
                            n.language
                                .as_deref()
                                .is_some_and(|l| l.eq_ignore_ascii_case(target))
                                && n.is_alias != Some(true)
                        })
                        .max_by_key(|n| u8::from(n.is_primary == Some(true)))
                        .and_then(|n| n.name.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                }
                if localized_overview.is_none() {
                    localized_overview = tr
                        .overview_translations
                        .iter()
                        .find(|o| {
                            o.language
                                .as_deref()
                                .is_some_and(|l| l.eq_ignore_ascii_case(target))
                        })
                        .and_then(|o| o.overview.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                }
            }
            for nt in &tr.name_translations {
                if let Some(n) = nt.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    translation_aliases.push(n.to_string());
                }
                for a in nt.aliases.iter().flatten() {
                    let trimmed = a.trim();
                    if !trimmed.is_empty() {
                        translation_aliases.push(trimmed.to_string());
                    }
                }
            }
        }

        let name = localized_name
            .or_else(|| original_name.clone())
            .unwrap_or_default();
        let overview = localized_overview.or_else(|| {
            raw.overview
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });

        let year = raw
            .year
            .as_ref()
            .and_then(TvdbYearRaw::as_year)
            .or_else(|| {
                raw.first_aired
                    .as_deref()
                    .and_then(|d| d.get(0..4))
                    .and_then(|y| y.parse().ok())
            });

        // Collect unique aliases: preserve explicit TVDB `aliases` (deduped case-insensitively),
        // plus original/translated names when distinct from the resolved display `name`.
        let mut aliases = Vec::new();
        let mut push_alias = |cand: &str, skip_if_primary: bool| {
            let trimmed = cand.trim();
            if !trimmed.is_empty()
                && (!skip_if_primary || !trimmed.eq_ignore_ascii_case(&name))
                && !aliases.iter().any(|e: &String| e.eq_ignore_ascii_case(trimmed))
            {
                aliases.push(trimmed.to_string());
            }
        };
        for a in &raw.aliases {
            if let Some(n) = a.name.as_deref() {
                push_alias(n, false);
            }
        }
        if let Some(ref orig) = original_name {
            push_alias(orig, true);
        }
        for ta in &translation_aliases {
            push_alias(ta, true);
        }

        // Artwork selection: prefer matching language / language-neutral, highest score.
        let poster_url = select_best_artwork(
            &raw.artworks,
            ARTWORK_TYPE_SERIES_POSTER,
            None,
            pref_lang,
        )
        .or_else(|| normalize_tvdb_image_url(raw.image));
        let backdrop_url = select_best_artwork(
            &raw.artworks,
            ARTWORK_TYPE_SERIES_BACKDROP,
            None,
            pref_lang,
        );

        let mut season_poster_by_id: HashMap<i64, String> = HashMap::new();
        for s in &raw.seasons {
            if let Some(sid) = s.id
                && let Some(url) =
                    select_best_artwork(&raw.artworks, ARTWORK_TYPE_SEASON_POSTER, Some(sid), pref_lang)
            {
                season_poster_by_id.insert(sid, url);
            }
        }

        // Prefer seasons matching `defaultSeasonType` (so season posters/names align with
        // `/episodes/default`), falling back to `"official"` and finally all seasons.
        let default_type_seasons: Vec<_> = match raw.default_season_type {
            Some(dst) => raw
                .seasons
                .iter()
                .filter(|s| s.season_type.as_ref().and_then(|t| t.id) == Some(dst))
                .collect(),
            None => Vec::new(),
        };
        let active_seasons: Vec<_> = if !default_type_seasons.is_empty() {
            default_type_seasons
        } else {
            let official_seasons: Vec<_> = raw
                .seasons
                .iter()
                .filter(|s| {
                    s.season_type
                        .as_ref()
                        .and_then(|t| t.kind.as_deref())
                        .is_some_and(|k| k.eq_ignore_ascii_case("official"))
                })
                .collect();
            if official_seasons.is_empty() {
                raw.seasons.iter().collect()
            } else {
                official_seasons
            }
        };

        let mut seasons_by_num: HashMap<i32, TvdbSeasonSummary> = HashMap::new();
        for s in active_seasons {
            let Some(num) = s.number else {
                continue;
            };
            if num < 0 {
                continue;
            }
            let season_poster = s
                .id
                .and_then(|sid| season_poster_by_id.get(&sid).cloned())
                .or_else(|| normalize_tvdb_image_url(s.image.clone()));
            let season_name = s
                .name
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_string);
            seasons_by_num
                .entry(num)
                .and_modify(|existing| {
                    if existing.name.is_none() {
                        existing.name = season_name.clone();
                    }
                    if existing.poster_url.is_none() {
                        existing.poster_url = season_poster.clone();
                    }
                })
                .or_insert(TvdbSeasonSummary {
                    season_number: num,
                    name: season_name,
                    poster_url: season_poster,
                });
        }
        let mut seasons: Vec<TvdbSeasonSummary> = seasons_by_num.into_values().collect();
        seasons.sort_by_key(|s| s.season_number);
        let season_numbers: Vec<i32> = seasons.iter().map(|s| s.season_number).collect();

        let mut genres = Vec::new();
        for g in raw.genres {
            if let Some(gn) = g.name.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
                && !genres.iter().any(|e: &String| e.eq_ignore_ascii_case(&gn))
            {
                genres.push(gn);
            }
        }

        let network_name = raw
            .latest_network
            .and_then(|n| n.name)
            .or_else(|| raw.original_network.and_then(|n| n.name))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let content_rating = select_content_rating(&raw.content_ratings, pref_country);
        let airs_days = raw.airs_days.map(|d| d.to_vec()).unwrap_or_default();
        let airs_time = raw
            .airs_time
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        Ok(Some(ConditionalFetch::Modified {
            value: TvdbSeriesExtended {
                tvdb_id: raw.id,
                name,
                original_name,
                slug: raw.slug.filter(|s| !s.trim().is_empty()),
                overview,
                first_aired: raw.first_aired.filter(|s| !s.trim().is_empty()),
                last_aired: raw.last_aired.filter(|s| !s.trim().is_empty()),
                next_aired: raw.next_aired.filter(|s| !s.trim().is_empty()),
                status: normalize_tvdb_status(raw.status.and_then(|s| s.name).as_deref()),
                year,
                original_language: raw
                    .original_language
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty()),
                original_country: raw
                    .original_country
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty()),
                poster_url,
                backdrop_url,
                runtime_mins: raw.average_runtime.filter(|&r| r > 0),
                network_name,
                content_rating,
                genres,
                airs_days,
                airs_time,
                imdb_id,
                tmdb_id,
                aliases,
                season_numbers,
                seasons,
            },
            etag,
        }))
    }

    pub async fn series_episodes(
        &self,
        tvdb_id: i32,
        season_type: &str,
    ) -> Result<Vec<TvdbEpisode>> {
        self.series_episodes_in_language(tvdb_id, season_type, None)
            .await
    }

    async fn fetch_episodes_pages_conditional(
        &self,
        path: &str,
        if_none_match: Option<&str>,
    ) -> Result<ConditionalFetch<Vec<TvdbEpisode>>> {
        let mut episodes = Vec::new();
        let mut seen_ids = HashSet::new();
        let mut single_page_etag: Option<String> = None;
        for page in 0..MAX_EPISODE_PAGES {
            let query = [("page", page.to_string())];
            let page_etag = if page == 0 { if_none_match } else { None };
            let Some(fetched): Option<ConditionalFetch<TvdbEpisodesResponse>> =
                self.authorized_get_conditional(path, &query, page_etag).await?
            else {
                break;
            };
            let ConditionalFetch::Modified { value: resp, etag } = fetched else {
                if page == 0 {
                    return Ok(ConditionalFetch::NotModified);
                }
                break;
            };
            let has_next = resp
                .links
                .and_then(|l| l.next)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .is_some();
            if page == 0 && !has_next {
                single_page_etag = etag;
            }
            let raw_eps = resp.data.map(|d| d.episodes).unwrap_or_default();
            if raw_eps.is_empty() {
                break;
            }
            let mut added_this_page = 0usize;
            for ep in raw_eps {
                let (Some(season_number), Some(episode_number)) = (ep.season_number, ep.number)
                else {
                    continue;
                };
                if season_number < 0 || episode_number < 0 || !seen_ids.insert(ep.id) {
                    continue;
                }
                episodes.push(TvdbEpisode {
                    id: ep.id,
                    season_number,
                    episode_number,
                    absolute_number: ep.absolute_number.filter(|&n| n > 0),
                    title: ep.name.filter(|s| !s.trim().is_empty()),
                    overview: ep.overview.filter(|s| !s.trim().is_empty()),
                    air_date: ep.aired.filter(|s| !s.trim().is_empty()),
                    runtime_mins: ep.runtime.filter(|&r| r > 0),
                    image_url: normalize_tvdb_image_url(ep.image),
                    airs_before_season: ep.airs_before_season.filter(|&n| n >= 0),
                    airs_before_episode: ep.airs_before_episode.filter(|&n| n > 0),
                    airs_after_season: ep.airs_after_season.filter(|&n| n >= 0),
                });
                added_this_page += 1;
                if episodes.len() >= MAX_SERIES_EPISODES {
                    break;
                }
            }
            if added_this_page == 0 || episodes.len() >= MAX_SERIES_EPISODES || !has_next {
                break;
            }
        }
        Ok(ConditionalFetch::Modified {
            value: episodes,
            etag: single_page_etag,
        })
    }

    pub async fn series_episodes_in_language(
        &self,
        tvdb_id: i32,
        season_type: &str,
        lang: Option<&str>,
    ) -> Result<Vec<TvdbEpisode>> {
        match self
            .series_episodes_in_language_conditional(tvdb_id, season_type, lang, None)
            .await?
        {
            ConditionalFetch::Modified { value, .. } => Ok(value),
            ConditionalFetch::NotModified => {
                bail!("TVDB v4 /series/{tvdb_id}/episodes returned unexpected 304 Not Modified")
            }
        }
    }

    /// Conditionally fetches series episodes with optional page-0 `If-None-Match` (`ETag`)
    /// revalidation. Only returns a reusable `etag` when the episode list fits in a single page
    /// without needing cross-endpoint translation backfill.
    pub async fn series_episodes_in_language_conditional(
        &self,
        tvdb_id: i32,
        season_type: &str,
        lang: Option<&str>,
        if_none_match: Option<&str>,
    ) -> Result<ConditionalFetch<Vec<TvdbEpisode>>> {
        if tvdb_id <= 0 {
            return Ok(ConditionalFetch::Modified {
                value: Vec::new(),
                etag: None,
            });
        }
        let clean_type = season_type.trim();
        let clean_type = if clean_type.is_empty() {
            "default"
        } else if clean_type
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            clean_type
        } else {
            bail!("Invalid TVDB season_type");
        };

        let clean_lang = match lang.map(str::trim).filter(|s| !s.is_empty()) {
            Some(l)
                if l.len() <= 16
                    && l.chars()
                        .all(|c| c.is_ascii_alphabetic() || c == '-' || c == '_') =>
            {
                Some(l.to_ascii_lowercase())
            }
            Some(_) => bail!("Invalid TVDB translation language"),
            None => None,
        };

        let fallback_path = format!("/series/{tvdb_id}/episodes/{clean_type}");
        let Some(lang_code) = clean_lang else {
            return self
                .fetch_episodes_pages_conditional(&fallback_path, if_none_match)
                .await;
        };

        let localized_path = format!("{fallback_path}/{lang_code}");
        let localized_fetch = self
            .fetch_episodes_pages_conditional(&localized_path, if_none_match)
            .await?;
        let ConditionalFetch::Modified {
            value: mut episodes,
            etag: mut reusable_etag,
        } = localized_fetch
        else {
            return Ok(ConditionalFetch::NotModified);
        };
        if episodes.is_empty() {
            return match self
                .fetch_episodes_pages_conditional(&fallback_path, None)
                .await?
            {
                ConditionalFetch::Modified { value, .. } => Ok(ConditionalFetch::Modified {
                    value,
                    etag: None,
                }),
                ConditionalFetch::NotModified => Ok(ConditionalFetch::Modified {
                    value: Vec::new(),
                    etag: None,
                }),
            };
        }

        // TVDB v4 `/episodes/{season_type}/{lang}` performs strict language lookup without
        // server-side fallback, so partially-translated series return `name: null` on untranslated
        // episodes. Backfill missing titles/overviews from the unlocalized endpoint when needed.
        if episodes.iter().any(|ep| ep.title.is_none()) {
            reusable_etag = None;
            if let Ok(ConditionalFetch::Modified {
                value: native_eps, ..
            }) = self
                .fetch_episodes_pages_conditional(&fallback_path, None)
                .await
                && !native_eps.is_empty()
            {
                let native_by_id: HashMap<i64, (Option<String>, Option<String>)> = native_eps
                    .into_iter()
                    .map(|ep| (ep.id, (ep.title, ep.overview)))
                    .collect();
                for ep in &mut episodes {
                    if let Some((native_title, native_overview)) = native_by_id.get(&ep.id) {
                        if ep.title.is_none() {
                            ep.title = native_title.clone();
                        }
                        if ep.overview.is_none() {
                            ep.overview = native_overview.clone();
                        }
                    }
                }
            }
        }
        Ok(ConditionalFetch::Modified {
            value: episodes,
            etag: reusable_etag,
        })
    }

    /// Searches TVDB v4 for TV series (`GET /search?query=...&type=series[&year=...]`).
    pub async fn search_series(
        &self,
        query_text: &str,
        year: Option<i32>,
    ) -> Result<Vec<TvdbSearchResult>> {
        let clean_query = query_text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        if clean_query.is_empty() {
            return Ok(Vec::new());
        }
        let mut params = vec![
            ("query", clean_query),
            ("type", "series".to_string()),
        ];
        if let Some(y) = year.filter(|&y| (1870..=2100).contains(&y)) {
            params.push(("year", y.to_string()));
        }
        let Some(resp): Option<TvdbSearchResponse> =
            self.authorized_get("/search", &params).await?
        else {
            return Ok(Vec::new());
        };

        let pref_lang = self.preferences.preferred_tvdb_lang();
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for item in resp.data {
            if item
                .kind
                .as_deref()
                .map(str::trim)
                .is_some_and(|k| !k.is_empty() && !k.eq_ignore_ascii_case("series"))
            {
                continue;
            }
            let tvdb_id = item
                .tvdb_id
                .as_ref()
                .and_then(TvdbYearRaw::as_year)
                .or_else(|| item.id.as_ref().and_then(TvdbYearRaw::as_year))
                .or_else(|| {
                    item.object_id
                        .as_deref()
                        .and_then(|oid| oid.strip_prefix("series-").or(Some(oid)))
                        .and_then(|s| s.parse::<i32>().ok())
                        .filter(|&v| v > 0)
                });
            let Some(tvdb_id) = tvdb_id else {
                continue;
            };
            if !seen.insert(tvdb_id) {
                continue;
            }

            let original_name = item
                .name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let translated_name = if self.preferences.prefer_english_titles {
                pref_lang
                    .and_then(|l| item.translations.get(l).and_then(|v| v.as_deref()))
                    .or_else(|| item.translations.get("eng").and_then(|v| v.as_deref()))
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        item.name_translated
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    })
            } else {
                pref_lang
                    .filter(|&l| l != "eng")
                    .and_then(|l| item.translations.get(l).and_then(|v| v.as_deref()))
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            };
            let name = match translated_name.or_else(|| original_name.clone()) {
                Some(n) => n,
                None => continue,
            };

            let overview = pref_lang
                .and_then(|l| item.overviews.get(l).and_then(|v| v.as_deref()))
                .or_else(|| item.overviews.get("eng").and_then(|v| v.as_deref()))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    item.overview
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                });

            let year = item
                .year
                .as_ref()
                .and_then(TvdbYearRaw::as_year)
                .or_else(|| {
                    item.first_air_time
                        .as_deref()
                        .and_then(|d| d.get(0..4))
                        .and_then(|y| y.parse().ok())
                });

            let (imdb_id, tmdb_id) = extract_remote_ids(&item.remote_ids);
            let poster_url =
                normalize_tvdb_image_url(item.image_url).or_else(|| normalize_tvdb_image_url(item.thumbnail));

            let mut aliases = Vec::new();
            for a in item.aliases.into_iter().flatten() {
                let t = a.trim();
                if !t.is_empty()
                    && !t.eq_ignore_ascii_case(&name)
                    && !aliases.iter().any(|e: &String| e.eq_ignore_ascii_case(t))
                {
                    aliases.push(t.to_string());
                }
            }

            out.push(TvdbSearchResult {
                tvdb_id,
                name,
                original_name,
                year,
                overview,
                poster_url,
                status: normalize_tvdb_status(item.status.as_deref()),
                original_language: item
                    .primary_language
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty()),
                imdb_id,
                tmdb_id,
                aliases,
            });
        }
        Ok(out)
    }

    /// Resolves an external remote ID (e.g. IMDb `"tt0903747"` or TMDB TV ID) to all matching
    /// TVDB series candidates (deduplicated by `tvdb_id`).
    ///
    /// Numeric IDs can collide across external providers (TMDB, TVMaze, Zap2it, etc.), so callers
    /// resolving numeric TMDB IDs should iterate candidates and verify `series_extended.tmdb_id`.
    pub async fn find_all_series_by_remote_id(
        &self,
        remote_id: &str,
    ) -> Result<Vec<TvdbSearchResult>> {
        let trimmed = remote_id.trim();
        if trimmed.is_empty()
            || trimmed.len() > 64
            || !trimmed
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Ok(Vec::new());
        }
        let path = format!("/search/remoteid/{trimmed}");
        let Some(resp): Option<TvdbRemoteIdSearchResponse> =
            self.authorized_get(&path, &[]).await?
        else {
            return Ok(Vec::new());
        };
        let is_imdb = trimmed.starts_with("tt")
            && trimmed.len() > 2
            && trimmed[2..].bytes().all(|b| b.is_ascii_digit());
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for m in resp.data {
            let Some(s) = m.series else {
                continue;
            };
            if s.id <= 0 || !seen.insert(s.id) {
                continue;
            }
            let name = s.name.unwrap_or_default().trim().to_string();
            let year = s
                .year
                .as_ref()
                .and_then(TvdbYearRaw::as_year)
                .or_else(|| {
                    s.first_aired
                        .as_deref()
                        .and_then(|d| d.get(0..4))
                        .and_then(|y| y.parse().ok())
                });
            out.push(TvdbSearchResult {
                tvdb_id: s.id,
                name: name.clone(),
                original_name: (!name.is_empty()).then_some(name),
                year,
                overview: s.overview.filter(|v| !v.trim().is_empty()),
                poster_url: normalize_tvdb_image_url(s.image),
                status: normalize_tvdb_status(s.status.and_then(|st| st.name).as_deref()),
                original_language: s
                    .original_language
                    .map(|v| v.trim().to_ascii_lowercase())
                    .filter(|v| !v.is_empty()),
                imdb_id: is_imdb.then(|| trimmed.to_string()),
                tmdb_id: None,
                aliases: Vec::new(),
            });
        }
        Ok(out)
    }

    /// Resolves an external remote ID (e.g. IMDb `"tt0903747"`) to the first matching TVDB series.
    pub async fn find_series_by_remote_id(
        &self,
        remote_id: &str,
    ) -> Result<Option<TvdbSearchResult>> {
        Ok(self
            .find_all_series_by_remote_id(remote_id)
            .await?
            .into_iter()
            .next())
    }

    async fn updates_by_type(
        &self,
        since_unix: i64,
        entity_type: &str,
        max_pages: usize,
    ) -> Result<Vec<TvdbUpdateRecord>> {
        if since_unix <= 0 {
            return Ok(Vec::new());
        }
        let capped_pages = max_pages.clamp(1, MAX_UPDATES_PAGES);
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for page in 0..capped_pages {
            let query = [
                ("page", page.to_string()),
                ("since", since_unix.to_string()),
                ("type", entity_type.to_string()),
            ];
            let Some(resp): Option<TvdbUpdatesResponse> =
                self.authorized_get("/updates", &query).await?
            else {
                break;
            };
            if resp.data.is_empty() {
                break;
            }
            let mut added = 0usize;
            for item in resp.data {
                let Some(record_id) = item.record_id.filter(|&id| id > 0) else {
                    continue;
                };
                if !seen.insert(record_id) {
                    continue;
                }
                let method = item
                    .method
                    .map(|m| m.trim().to_ascii_lowercase())
                    .filter(|m| !m.is_empty())
                    .unwrap_or_else(|| match item.method_int {
                        Some(1) => "create".to_string(),
                        Some(3) => "delete".to_string(),
                        _ => "update".to_string(),
                    });
                out.push(TvdbUpdateRecord {
                    entity_type: item
                        .entity_type
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| entity_type.to_string()),
                    record_id,
                    series_id: item.series_id.filter(|&id| id > 0),
                    method,
                    timestamp: item.time_stamp.unwrap_or(since_unix),
                });
                added += 1;
            }
            if added == 0
                || resp
                    .links
                    .and_then(|l| l.next)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .is_none()
            {
                break;
            }
        }
        Ok(out)
    }

    /// Fetches incremental TVDB series updates since `since_unix` (`GET /updates?page=...&since=...&type=series`).
    pub async fn series_updates(
        &self,
        since_unix: i64,
        max_pages: usize,
    ) -> Result<Vec<TvdbUpdateRecord>> {
        self.updates_by_type(since_unix, "series", max_pages).await
    }

    /// Fetches incremental TVDB episode updates since `since_unix` (`GET /updates?page=...&since=...&type=episodes`),
    /// exposing parent `series_id` when present so episode-only edits boost their parent series.
    pub async fn episode_updates(
        &self,
        since_unix: i64,
        max_pages: usize,
    ) -> Result<Vec<TvdbUpdateRecord>> {
        self.updates_by_type(since_unix, "episodes", max_pages)
            .await
    }
}

/// Normalizes TheTVDB v4 status labels (`"Continuing"`, `"Ended"`, `"Upcoming"`) into Marquee's
/// canonical lowercase status values (`"continuing"`, `"ended"`, `"announced"`).
fn normalize_tvdb_status(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = match trimmed.to_ascii_lowercase().as_str() {
        "continuing" | "returning series" => "continuing".to_string(),
        "ended" | "canceled" | "cancelled" => "ended".to_string(),
        "upcoming" | "planned" | "announced" | "in production" | "post production" | "rumored"
        | "pilot" | "tba" => "announced".to_string(),
        other => other.to_string(),
    };
    Some(normalized)
}

fn select_best_artwork(
    artworks: &[TvdbArtworkRaw],
    kind: i32,
    season_id: Option<i64>,
    pref_lang: Option<&str>,
) -> Option<String> {
    let mut best: Option<(u8, i64, String)> = None;
    for art in artworks {
        if art.kind != Some(kind) {
            continue;
        }
        if let Some(sid) = season_id
            && art.season_id != Some(sid)
        {
            continue;
        }
        let Some(url) = normalize_tvdb_image_url(art.image.clone()) else {
            continue;
        };
        let lang_rank: u8 = match art.language.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(l) if pref_lang.is_some_and(|p| l.eq_ignore_ascii_case(p)) => 4,
            None => 3, // language-neutral artwork (ideal for backdrops & clean posters)
            Some(l) if l.eq_ignore_ascii_case("eng") => 2,
            Some(_) => 1,
        };
        let score_key = art.score.map(|s| (s * 100.0) as i64).unwrap_or(0);
        let replace = match &best {
            None => true,
            Some((b_lang, b_score, _)) => (lang_rank, score_key) > (*b_lang, *b_score),
        };
        if replace {
            best = Some((lang_rank, score_key, url));
        }
    }
    best.map(|(_, _, url)| url)
}

fn select_content_rating(
    ratings: &[dto::TvdbContentRatingRaw],
    pref_country: Option<&str>,
) -> Option<String> {
    let preferred_countries: Vec<&str> = match pref_country {
        Some("usa") | None => vec!["usa"],
        Some(c) => vec![c, "usa"],
    };
    for target in preferred_countries {
        if let Some(found) = ratings.iter().find(|r| {
            r.country
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case(target))
                && r.name.as_deref().is_some_and(|n| !n.trim().is_empty())
        }) {
            return found.name.as_deref().map(|s| s.trim().to_string());
        }
    }
    ratings
        .iter()
        .find_map(|r| r.name.as_deref().map(str::trim).filter(|s| !s.is_empty()))
        .map(str::to_string)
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

        let by_imdb = relay.find_series_by_remote_id("tt22248376").await.unwrap().unwrap();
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

        let hits = relay.search_series("  Breaking   Bad  ", None).await.unwrap();
        assert_eq!(hits.len(), 1);

        let ep_updates = relay.episode_updates(1_700_000_400, 2).await.unwrap();
        assert_eq!(ep_updates.len(), 1);
        assert_eq!(ep_updates[0].record_id, 99901);
        assert_eq!(ep_updates[0].series_id, Some(81189));
        assert_eq!(ep_updates[0].method, "create");

        let received = server.received_requests().await.unwrap();
        let search_req = received.iter().find(|r| r.url.path() == "/search").unwrap();
        assert_eq!(search_req.url.query(), Some("query=breaking+bad&type=series"));
        assert!(
            search_req
                .headers
                .get("accept-encoding")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.contains("gzip"))
        );

        let updates_req = received.iter().find(|r| r.url.path() == "/updates").unwrap();
        assert_eq!(
            updates_req.url.query(),
            Some("page=0&since=1700000400&type=episodes")
        );
    }

    #[tokio::test]
    async fn partial_episode_translations_backfill_missing_titles_and_default_season_type_and_remote_ids_work() {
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

        let ext_first = relay.series_extended_conditional(81189, None).await.unwrap().unwrap();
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
