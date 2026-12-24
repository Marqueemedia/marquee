//! Hardened TMDB v3/v4 metadata provider client and shared HTTP/projection utilities.
//!
//! Owns `TmdbClient` configuration, v3 API-key / v4 bearer auth dispatch, `HttpResilience`
//! GET helpers (`get_json`, `get_json_opt`), and shared string/image/
//! status/credit helpers. Does *not* own endpoint-specific movie (`tmdb::movies`), TV/episode
//! (`tmdb::tv`), discover/person (`tmdb::discover`), or raw DTO definitions (`tmdb::dto`).
//! Invariants: validates base URLs against SSRF/embedded credentials, disables HTTP redirects,
//! bounds JSON payloads, and applies `"tmdb"` rate-limit/retry/circuit-breaker resilience.

mod discover;
mod dto;
mod movies;
mod tv;
mod v4;

use std::collections::HashSet;
use std::hash::Hash;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use secrecy::{ExposeSecret, SecretString};

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, SMALL_MAX_RESPONSE_BYTES, read_limited_json,
    redact_url_secrets, validate_base_url,
};
use crate::metadata::{ConditionalFetch, send_with_resilience};
use crate::resilience::HttpResilience;

pub use self::dto::{
    TmdbCollectionDetails, TmdbCollectionPart, TmdbCreditPerson, TmdbDiscoverEntry,
    TmdbDiscoverPage, TmdbEpisodeGroupDetails, TmdbEpisodeGroupSeason, TmdbEpisodeGroupSummary,
    TmdbEpisodeSummary, TmdbMovieDetails, TmdbMultiSearchResult, TmdbPersonCreditEntry,
    TmdbPersonDetails, TmdbPersonSearchResult, TmdbPreferences, TmdbSearchResult,
    TmdbSeasonSummary, TmdbTestOutcome, TmdbTvDetails, episode_group_type_label,
};

pub use self::v4::{DEFAULT_TMDB_V4_BASE_URL, TmdbV4ListSummary, TmdbV4UserClient};

pub const DEFAULT_TMDB_BASE_URL: &str = "https://api.themoviedb.org/3";
pub const DEFAULT_TMDB_LANGUAGE: &str = "en-US";
pub const DEFAULT_TMDB_REGION: &str = "US";
pub const TMDB_IMAGE_BASE: &str = "https://image.tmdb.org/t/p/w500";
pub const TMDB_BACKDROP_BASE: &str = "https://image.tmdb.org/t/p/w1280";
pub const TMDB_PROFILE_BASE: &str = "https://image.tmdb.org/t/p/w185";

pub(super) const TMDB_TIMEOUT: Duration = Duration::from_secs(15);
pub(super) const MAX_STORED_CAST: usize = 20;
const MAX_STORED_CREW: usize = 12;

#[derive(Clone)]
enum TmdbAuth {
    ApiKey(SecretString),
    KeylessRelay { bearer_token: Option<SecretString> },
}

/// Hardened TMDB v3/v4 client with SSRF validation, 429 Retry-After backoff, and bounded JSON parsing.
///
/// Supports direct upstream API-key/v4-Bearer auth as well as keyless caching-relay mode.
#[derive(Clone)]
pub struct TmdbClient {
    http: HttpClientFactory,
    resilience: HttpResilience,
    base_url: String,
    auth: TmdbAuth,
    pub(super) preferences: TmdbPreferences,
}

impl std::fmt::Debug for TmdbClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TmdbClient")
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("token_type", &self.token_type_label())
            .field("preferences", &self.preferences)
            .finish()
    }
}

impl TmdbClient {
    /// Creates a new `TmdbClient` after validating the API key and SSRF-checking `base_url`.
    pub fn new(
        http: HttpClientFactory,
        base_url: impl AsRef<str>,
        api_key: impl Into<SecretString>,
        preferences: TmdbPreferences,
    ) -> Result<Self> {
        let api_key = api_key.into();
        if api_key.expose_secret().trim().is_empty() {
            bail!("TMDB API key is required");
        }
        let clean_base = validate_base_url(base_url.as_ref(), DEFAULT_TMDB_BASE_URL)?;
        let parsed_base = url::Url::parse(&clean_base).context("Invalid TMDB base URL")?;
        if !parsed_base.username().is_empty() || parsed_base.password().is_some() {
            bail!("TMDB base URL must not contain embedded username or password credentials");
        }

        Ok(Self {
            http,
            resilience: HttpResilience::new(),
            base_url: clean_base,
            auth: TmdbAuth::ApiKey(api_key),
            preferences: normalize_tmdb_preferences(preferences),
        })
    }

    /// Creates a keyless `TmdbClient` targeting a caching metadata relay (e.g. `marquee-tmdb-relay`).
    ///
    /// Refuses direct `api.themoviedb.org` URLs because upstream TMDB requires an API key.
    pub fn new_relay(
        http: HttpClientFactory,
        relay_base_url: impl AsRef<str>,
        preferences: TmdbPreferences,
    ) -> Result<Self> {
        let clean_base = super::validate_relay_base_url(
            relay_base_url.as_ref(),
            "TMDB",
            "api.themoviedb.org",
            DEFAULT_TMDB_BASE_URL,
        )?;

        Ok(Self {
            http,
            resilience: HttpResilience::new(),
            base_url: clean_base,
            auth: TmdbAuth::KeylessRelay { bearer_token: None },
            preferences: normalize_tmdb_preferences(preferences),
        })
    }

    /// Attaches an optional static Bearer token (`RELAY_AUTH_TOKEN`) for private self-hosted
    /// metadata relays. Ignored in direct API-key mode; never sends credentials to public relays
    /// when `None`.
    pub fn with_relay_bearer_token(mut self, token: Option<SecretString>) -> Self {
        let clean = token.filter(|t| !t.expose_secret().trim().is_empty());
        if let TmdbAuth::KeylessRelay {
            ref mut bearer_token,
        } = self.auth
        {
            *bearer_token = clean;
        }
        self
    }

    /// Returns `true` when this client runs in relay mode (public keyless or private Bearer relay).
    pub fn is_relay(&self) -> bool {
        matches!(self.auth, TmdbAuth::KeylessRelay { .. })
    }

    /// Attaches a shared instance-owned `HttpResilience` coordinator (rate limiter + circuit breaker).
    pub fn with_resilience(mut self, resilience: HttpResilience) -> Self {
        self.resilience = resilience;
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn preferences(&self) -> &TmdbPreferences {
        &self.preferences
    }

    fn normalized_token(&self) -> Option<&str> {
        match &self.auth {
            TmdbAuth::KeylessRelay { bearer_token } => bearer_token
                .as_ref()
                .map(|secret| super::strip_bearer_prefix(secret.expose_secret())),
            TmdbAuth::ApiKey(secret) => Some(super::strip_bearer_prefix(secret.expose_secret())),
        }
    }

    fn is_v4_bearer(&self) -> bool {
        match &self.auth {
            TmdbAuth::KeylessRelay { bearer_token } => bearer_token.is_some(),
            TmdbAuth::ApiKey(_) => self
                .normalized_token()
                .is_some_and(|token| token.len() > 60 && token.contains('.')),
        }
    }

    fn token_type_label(&self) -> &'static str {
        match &self.auth {
            TmdbAuth::KeylessRelay { .. } => "relay",
            TmdbAuth::ApiKey(_) => {
                if self.is_v4_bearer() {
                    "v4_bearer"
                } else {
                    "v3_api_key"
                }
            }
        }
    }

    fn build_get(&self, client: &reqwest::Client, url: &str) -> reqwest::RequestBuilder {
        let req = client
            .get(url)
            .header(reqwest::header::ACCEPT, "application/json")
            .timeout(TMDB_TIMEOUT);
        match self.normalized_token() {
            None => req,
            Some(token) if self.is_v4_bearer() => req.bearer_auth(token),
            Some(token) => req.query(&[("api_key", token)]),
        }
    }

    pub(super) async fn get_json_conditional<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
        if_none_match: Option<&str>,
        context_msg: &str,
    ) -> Result<ConditionalFetch<T>> {
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let url = format!("{}{}", self.base_url, path);
        let mut sorted_query: Vec<(&str, &str)> = query.to_vec();
        sorted_query.sort_by(|a, b| a.0.cmp(b.0).then_with(|| a.1.cmp(b.1)));
        let clean_etag = if_none_match.map(str::trim).filter(|s| !s.is_empty());
        let provider_label = if self.is_relay() {
            "tmdb_relay"
        } else {
            "tmdb"
        };
        let res = send_with_resilience(&self.resilience, provider_label, || {
            let mut req = self.build_get(&client, &url);
            if !sorted_query.is_empty() {
                req = req.query(&sorted_query);
            }
            if let Some(etag) = clean_etag {
                req = req.header(reqwest::header::IF_NONE_MATCH, etag);
            }
            req
        })
        .await
        .with_context(|| context_msg.to_string())?;

        if res.status() == StatusCode::NOT_MODIFIED {
            return Ok(ConditionalFetch::NotModified);
        }
        if !res.status().is_success() {
            bail!("TMDB {} returned HTTP {}", path, res.status());
        }
        let etag = super::extract_etag_header(res.headers());
        let value = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .with_context(|| format!("Invalid TMDB JSON from {path}"))?;
        Ok(ConditionalFetch::Modified { value, etag })
    }

    pub(super) async fn get_json<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
        context_msg: &str,
    ) -> Result<T> {
        match self
            .get_json_conditional(path, query, None, context_msg)
            .await?
        {
            ConditionalFetch::Modified { value, .. } => Ok(value),
            ConditionalFetch::NotModified => {
                bail!("TMDB {path} returned unexpected 304 Not Modified without If-None-Match")
            }
        }
    }

    /// Performs a resilient TMDB GET, returning `Ok(None)` on HTTP 404 instead of an error.
    pub(super) async fn get_json_opt<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
        context_msg: &str,
    ) -> Result<Option<T>> {
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let url = format!("{}{}", self.base_url, path);
        let mut sorted_query: Vec<(&str, &str)> = query.to_vec();
        sorted_query.sort_by(|a, b| a.0.cmp(b.0).then_with(|| a.1.cmp(b.1)));
        let res = send_with_resilience(&self.resilience, "tmdb", || {
            let mut req = self.build_get(&client, &url);
            if !sorted_query.is_empty() {
                req = req.query(&sorted_query);
            }
            req
        })
        .await
        .with_context(|| context_msg.to_string())?;

        if res.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !res.status().is_success() {
            bail!("TMDB {} returned HTTP {}", path, res.status());
        }
        read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .map(Some)
            .with_context(|| format!("Invalid TMDB JSON from {path}"))
    }

    /// Queries `/find/{external_id}` with the specified `external_source`, returning `None` on 404.
    async fn find_by_external_id_raw(
        &self,
        external_id: &str,
        external_source: &str,
        context_msg: &str,
    ) -> Result<Option<dto::TmdbFindResponse>> {
        let path = format!("/find/{external_id}");
        let params = [
            ("external_source", external_source),
            ("language", self.preferences.language.as_str()),
        ];
        self.get_json_opt(&path, &params, context_msg).await
    }

    /// Verifies connectivity / API-key validity and measures latency against `/configuration`.
    pub async fn test_connection(&self) -> Result<TmdbTestOutcome> {
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let url = format!("{}/configuration", self.base_url);
        let started = Instant::now();
        let res = send_with_resilience(&self.resilience, "tmdb", || self.build_get(&client, &url))
            .await
            .context("Failed to connect to TMDB")?;
        if !res.status().is_success() {
            bail!("TMDB rejected the request (HTTP {})", res.status());
        }
        let body: serde_json::Value = read_limited_json(res, SMALL_MAX_RESPONSE_BYTES)
            .await
            .context("TMDB /configuration returned invalid JSON")?;
        if !body.is_object() || body.get("success") == Some(&serde_json::Value::Bool(false)) {
            bail!("TMDB /configuration returned an error payload");
        }
        Ok(TmdbTestOutcome {
            ok: true,
            token_type: self.token_type_label().to_string(),
            latency_ms: started.elapsed().as_millis() as u64,
        })
    }
}

/// Normalizes a BCP-47 language tag to canonical casing (`en-US`, `pt-BR`, `zh-Hant-TW`, `fr`)
/// so Cloudflare Tier-0 edge caches share keys across clients.
pub(super) fn normalize_bcp47_language(raw: &str) -> String {
    let parts: Vec<&str> = raw
        .trim()
        .split(['-', '_'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return DEFAULT_TMDB_LANGUAGE.to_string();
    }
    let mut out = Vec::with_capacity(parts.len());
    for (idx, seg) in parts.into_iter().enumerate() {
        if idx == 0 {
            out.push(seg.to_ascii_lowercase());
        } else if seg.len() == 4 && seg.bytes().all(|b| b.is_ascii_alphabetic()) {
            let mut chars = seg.chars();
            let mut titled = String::with_capacity(4);
            if let Some(first) = chars.next() {
                titled.push(first.to_ascii_uppercase());
            }
            for ch in chars {
                titled.push(ch.to_ascii_lowercase());
            }
            out.push(titled);
        } else if seg.len() == 2 && seg.bytes().all(|b| b.is_ascii_alphabetic()) {
            out.push(seg.to_ascii_uppercase());
        } else if seg.len() == 3 && seg.bytes().all(|b| b.is_ascii_digit()) {
            out.push(seg.to_string());
        } else {
            out.push(seg.to_ascii_lowercase());
        }
    }
    out.join("-")
}

/// Normalizes an ISO 3166-1 alpha-2 region code to uppercase (`US`, `GB`, `CA`).
pub(super) fn normalize_region_code(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        DEFAULT_TMDB_REGION.to_string()
    } else {
        trimmed.to_ascii_uppercase()
    }
}

fn normalize_tmdb_preferences(mut prefs: TmdbPreferences) -> TmdbPreferences {
    prefs.language = normalize_bcp47_language(&prefs.language);
    prefs.region = normalize_region_code(&prefs.region);
    prefs
}

pub(super) use super::normalize_search_query;

pub(super) fn normalize_compact_title(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// If a multi-word query (2–4 words, e.g. `"super kitties"`) could be a compound title
/// (`"SuperKitties"`), returns the whitespace/separator-collapsed fallback query.
pub(super) fn compact_search_fallback(query: &str) -> Option<String> {
    let trimmed = query.trim();
    let tokens: Vec<&str> = trimmed
        .split(|c: char| c.is_whitespace() || matches!(c, '-' | '_' | '.'))
        .filter(|t| !t.is_empty())
        .collect();
    if !(2..=4).contains(&tokens.len()) {
        return None;
    }
    let compact: String = tokens
        .into_iter()
        .flat_map(|t| t.chars().filter(|c| c.is_alphanumeric()))
        .flat_map(char::to_lowercase)
        .collect();
    if compact.chars().count() < 4 || compact.eq_ignore_ascii_case(trimmed) {
        return None;
    }
    Some(compact)
}

/// Prepends compact-query fallback results ahead of primary results while deduplicating by `key_fn`.
pub(super) fn merge_compact_fallback<T, K: Eq + Hash>(
    primary: Vec<T>,
    extra: Vec<T>,
    key_fn: impl Fn(&T) -> K,
) -> Vec<T> {
    let mut seen: HashSet<K> = extra.iter().map(&key_fn).collect();
    let mut merged = extra;
    for r in primary {
        if seen.insert(key_fn(&r)) {
            merged.push(r);
        }
    }
    merged
}

fn map_find_result(r: dto::TmdbMultiRaw, prefer_tv_fields: bool) -> TmdbSearchResult {
    let title = if prefer_tv_fields {
        non_empty_trimmed(r.name).or_else(|| non_empty_trimmed(r.title))
    } else {
        non_empty_trimmed(r.title).or_else(|| non_empty_trimmed(r.name))
    }
    .unwrap_or_default();
    let year = if prefer_tv_fields {
        parse_year(r.first_air_date.as_deref().or(r.release_date.as_deref()))
    } else {
        parse_year(r.release_date.as_deref().or(r.first_air_date.as_deref()))
    };
    TmdbSearchResult {
        tmdb_id: r.id,
        title,
        original_title: None,
        year,
        overview: non_empty(r.overview),
        poster_url: image_url(TMDB_IMAGE_BASE, r.poster_path),
        backdrop_url: image_url(TMDB_BACKDROP_BASE, r.backdrop_path),
        vote_average: r.vote_average.filter(|&v| v.is_finite() && v > 0.0),
    }
}

pub(super) fn is_valid_imdb_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

pub(super) fn non_empty(val: Option<String>) -> Option<String> {
    val.filter(|s| !s.is_empty())
}

pub(super) fn non_empty_trimmed(val: Option<String>) -> Option<String> {
    val.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

pub(super) fn image_url(base: &str, path: Option<String>) -> Option<String> {
    path.map(|p| p.trim().to_string())
        .filter(|p| {
            !p.is_empty()
                && !p.starts_with("//")
                && !p.contains("..")
                && !p.chars().any(char::is_control)
        })
        .map(|p| {
            if p.starts_with('/') {
                format!("{base}{p}")
            } else {
                format!("{base}/{p}")
            }
        })
}

pub(super) fn parse_year(date: Option<&str>) -> Option<i32> {
    date.and_then(|d| d.get(0..4)).and_then(|y| y.parse().ok())
}

pub(super) fn normalize_status(raw: Option<&str>) -> String {
    match raw.unwrap_or("").trim().to_ascii_lowercase().as_str() {
        "released" => "released".to_string(),
        "in production" | "post production" | "planned" | "rumored" | "pilot" => {
            "announced".to_string()
        }
        "returning series" => "continuing".to_string(),
        "ended" | "canceled" => "ended".to_string(),
        _ => "unknown".to_string(),
    }
}

/// Curated creative crew jobs stored locally on media items, with sort priority and display label.
fn curated_crew_job(job: &str) -> Option<(u8, &'static str, &'static str)> {
    match job.trim() {
        "Creator" => Some((0, "Creator", "Creating")),
        "Director" | "Series Director" => Some((1, "Director", "Directing")),
        "Screenplay" => Some((2, "Screenplay", "Writing")),
        "Writer" | "Teleplay" => Some((3, "Writer", "Writing")),
        "Story" => Some((4, "Story", "Writing")),
        "Original Music Composer" | "Music" => Some((5, "Composer", "Sound")),
        "Director of Photography" => Some((6, "Cinematographer", "Camera")),
        _ => None,
    }
}

pub(super) struct CrewAccumulator {
    tmdb_id: i32,
    name: String,
    profile_url: Option<String>,
    department: String,
    min_priority: u8,
    jobs: Vec<(u8, String)>,
}

pub(super) fn push_curated_crew(
    acc: &mut Vec<CrewAccumulator>,
    tmdb_id: i32,
    name: Option<String>,
    profile_path: Option<String>,
    raw_job: &str,
) {
    if tmdb_id <= 0 {
        return;
    }
    let Some((prio, label, dept)) = curated_crew_job(raw_job) else {
        return;
    };
    let Some(clean_name) = non_empty_trimmed(name) else {
        return;
    };
    let profile_url = image_url(TMDB_PROFILE_BASE, profile_path);

    if let Some(existing) = acc.iter_mut().find(|c| c.tmdb_id == tmdb_id) {
        if existing.profile_url.is_none() && profile_url.is_some() {
            existing.profile_url = profile_url;
        }
        if prio < existing.min_priority {
            existing.min_priority = prio;
            existing.department = dept.to_string();
        }
        if !existing.jobs.iter().any(|(_, j)| j == label) {
            existing.jobs.push((prio, label.to_string()));
        }
    } else {
        acc.push(CrewAccumulator {
            tmdb_id,
            name: clean_name,
            profile_url,
            department: dept.to_string(),
            min_priority: prio,
            jobs: vec![(prio, label.to_string())],
        });
    }
}

pub(super) fn finalize_crew(mut acc: Vec<CrewAccumulator>) -> Vec<TmdbCreditPerson> {
    acc.sort_by_key(|c| c.min_priority);
    acc.into_iter()
        .take(MAX_STORED_CREW)
        .enumerate()
        .map(|(idx, mut c)| {
            c.jobs.sort_by_key(|(p, _)| *p);
            let combined_job = c
                .jobs
                .into_iter()
                .map(|(_, j)| j)
                .collect::<Vec<_>>()
                .join(" · ");
            TmdbCreditPerson {
                tmdb_id: c.tmdb_id,
                name: c.name,
                credit_type: "crew".to_string(),
                department: Some(c.department),
                job: Some(combined_job),
                character_name: None,
                profile_url: c.profile_url,
                billing_order: idx as i32,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn normalize_status_maps_pilot_to_announced_and_unknown_to_unknown() {
        assert_eq!(normalize_status(Some("Released")), "released");
        assert_eq!(normalize_status(Some("Pilot")), "announced");
        assert_eq!(normalize_status(Some("Planned")), "announced");
        assert_eq!(normalize_status(Some("Returning Series")), "continuing");
        assert_eq!(normalize_status(Some("Canceled")), "ended");
        assert_eq!(normalize_status(Some("SomeFutureStatus")), "unknown");
        assert_eq!(normalize_status(None), "unknown");
    }

    #[tokio::test]
    async fn tv_season_episodes_treats_404_as_empty_and_parses_original_titles() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/tv/100/season/99"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/movie/55"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 55,
                "title": "Spirited Away",
                "original_title": "千と千尋の神隠し",
                "release_date": "2001-07-20",
                "status": "Released",
                "original_language": "ja",
                "runtime": 125
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/tv/100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 100,
                "name": "Frieren: Beyond Journey's End",
                "original_name": "葬送のフリーレン",
                "first_air_date": "2023-09-29",
                "status": "Pilot",
                "original_language": "ja"
            })))
            .mount(&server)
            .await;

        let client = TmdbClient::new(
            HttpClientFactory::new_default(),
            server.uri(),
            "test-v3-key",
            TmdbPreferences::default(),
        )
        .unwrap();

        let eps = client.tv_season_episodes(100, 99).await.unwrap();
        assert!(eps.is_empty());

        let movie = client.movie_details(55).await.unwrap();
        assert_eq!(movie.original_title.as_deref(), Some("千と千尋の神隠し"));

        let tv = client.tv_details(100).await.unwrap();
        assert_eq!(tv.original_name.as_deref(), Some("葬送のフリーレン"));
        assert_eq!(tv.status, "announced");
    }

    #[tokio::test]
    async fn parses_movie_and_tv_credits_and_person_endpoints() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/movie/693134"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 693134,
                "title": "Dune: Part Two",
                "release_date": "2024-02-27",
                "status": "Released",
                "credits": {
                    "cast": [
                        { "id": 1190668, "name": "Timothée Chalamet", "character": "Paul Atreides", "order": 0, "profile_path": "/tim.jpg" },
                        { "id": 505710, "name": "Zendaya", "character": "Chani", "order": 1, "profile_path": "/zen.jpg" }
                    ],
                    "crew": [
                        { "id": 137427, "name": "Denis Villeneuve", "department": "Directing", "job": "Director", "profile_path": "/dv.jpg" },
                        { "id": 137427, "name": "Denis Villeneuve", "department": "Writing", "job": "Screenplay", "profile_path": "/dv.jpg" },
                        { "id": 947, "name": "Hans Zimmer", "department": "Sound", "job": "Original Music Composer", "profile_path": "/hz.jpg" },
                        { "id": 999999, "name": "Ignored Exec", "department": "Production", "job": "Executive Producer" }
                    ]
                }
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/search/person"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [
                    {
                        "id": 137427,
                        "name": "Denis Villeneuve",
                        "profile_path": "/dv.jpg",
                        "known_for_department": "Directing",
                        "popularity": 42.5,
                        "known_for": [{ "title": "Dune" }, { "title": "Arrival" }]
                    }
                ]
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/person/137427"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 137427,
                "name": "Denis Villeneuve",
                "biography": "Canadian filmmaker.",
                "birthday": "1967-10-03",
                "known_for_department": "Directing",
                "profile_path": "/dv.jpg",
                "external_ids": { "imdb_id": "nm0898288" },
                "combined_credits": {
                    "cast": [],
                    "crew": [
                        { "id": 693134, "media_type": "movie", "title": "Dune: Part Two", "release_date": "2024-02-27", "department": "Directing", "job": "Director", "popularity": 95.0 },
                        { "id": 693134, "media_type": "movie", "title": "Dune: Part Two", "release_date": "2024-02-27", "department": "Writing", "job": "Screenplay", "popularity": 95.0 }
                    ]
                }
            })))
            .mount(&server)
            .await;

        let client = TmdbClient::new(
            HttpClientFactory::new_default(),
            server.uri(),
            "test-v3-key",
            TmdbPreferences::default(),
        )
        .unwrap();

        let movie = client.movie_details(693134).await.unwrap();
        assert_eq!(movie.credits.len(), 4);
        assert_eq!(movie.credits[0].name, "Timothée Chalamet");
        assert_eq!(movie.credits[0].credit_type, "cast");
        assert_eq!(movie.credits[2].name, "Denis Villeneuve");
        assert_eq!(
            movie.credits[2].job.as_deref(),
            Some("Director · Screenplay")
        );
        assert_eq!(movie.credits[3].name, "Hans Zimmer");
        assert_eq!(movie.credits[3].job.as_deref(), Some("Composer"));

        let people = client.search_person("Denis").await.unwrap();
        assert_eq!(people.len(), 1);
        assert_eq!(people[0].known_for_titles, vec!["Dune", "Arrival"]);

        let person = client.person_details(137427).await.unwrap().unwrap();
        assert_eq!(person.imdb_id.as_deref(), Some("nm0898288"));
        assert_eq!(person.credits.len(), 1);
        assert_eq!(
            person.credits[0].job.as_deref(),
            Some("Director · Screenplay")
        );
    }

    #[test]
    fn compact_search_fallback_collapses_compound_queries_only() {
        assert_eq!(
            compact_search_fallback("super kitties").as_deref(),
            Some("superkitties")
        );
        assert_eq!(
            compact_search_fallback("Spider-Man").as_deref(),
            Some("spiderman")
        );
        assert_eq!(compact_search_fallback("SuperKitties"), None);
        assert_eq!(compact_search_fallback("a b"), None);
        assert_eq!(normalize_compact_title("SuperKitties!"), "superkitties");
    }

    #[tokio::test]
    async fn tv_runtime_fallback_discover_route_params_and_configuration_error_guard() {
        use wiremock::matchers::{header, query_param, query_param_is_missing};

        let server = MockServer::start().await;

        // 1. TV series with empty `episode_run_time` falls back to `last_episode_to_air.runtime`.
        Mock::given(method("GET"))
            .and(path("/tv/200"))
            .and(header("accept", "application/json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 200,
                "name": "Streaming Show",
                "first_air_date": "2024-05-01",
                "status": "Returning Series",
                "episode_run_time": [],
                "last_episode_to_air": { "runtime": 52 }
            })))
            .expect(1)
            .mount(&server)
            .await;

        // 2. `/trending/all/week` page 1 omits default `page=1` and unsupported `region`/`include_adult`.
        Mock::given(method("GET"))
            .and(path("/trending/all/week"))
            .and(header("accept", "application/json"))
            .and(query_param("language", "en-US"))
            .and(query_param_is_missing("page"))
            .and(query_param_is_missing("region"))
            .and(query_param_is_missing("include_adult"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [{ "id": 1, "media_type": "movie", "title": "Trending Hit", "popularity": 100.0 }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        // 3. `/movie/upcoming` page 2 sends `page=2` and `region`, omits `include_adult`.
        Mock::given(method("GET"))
            .and(path("/movie/upcoming"))
            .and(query_param("page", "2"))
            .and(query_param("region", "US"))
            .and(query_param_is_missing("include_adult"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [{ "id": 2, "title": "Upcoming Hit", "popularity": 50.0 }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        // 4. `theaters` shelf sends `with_release_type=2|3` and omits default `include_adult=false` & `page=1`.
        Mock::given(method("GET"))
            .and(path("/discover/movie"))
            .and(query_param("with_release_type", "2|3"))
            .and(query_param("region", "US"))
            .and(query_param_is_missing("include_adult"))
            .and(query_param_is_missing("page"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [{ "id": 3, "title": "Theater Hit", "popularity": 75.0 }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        // 5. `/configuration` returning `{"success": false}` is rejected even on HTTP 200.
        Mock::given(method("GET"))
            .and(path("/configuration"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "success": false,
                "status_code": 7,
                "status_message": "Invalid API key"
            })))
            .expect(1)
            .mount(&server)
            .await;

        let relay = TmdbClient::new_relay(
            HttpClientFactory::new_default(),
            server.uri(),
            TmdbPreferences {
                language: "en_us".to_string(),
                region: "us".to_string(),
                include_adult: false,
            },
        )
        .unwrap();

        let tv = relay.tv_details(200).await.unwrap();
        assert_eq!(tv.runtime_mins, Some(52));

        let trending = relay.fetch_discover_shelf("trending", 1).await.unwrap();
        assert_eq!(trending.len(), 1);
        assert_eq!(trending[0].title, "Trending Hit");

        let upcoming = relay.fetch_discover_shelf("upcoming", 2).await.unwrap();
        assert_eq!(upcoming.len(), 1);

        let theaters = relay.fetch_discover_shelf("theaters", 1).await.unwrap();
        assert_eq!(theaters.len(), 1);

        assert!(relay.test_connection().await.is_err());

        // Verify exact alphabetical wire ordering, normalized BCP-47/region casing, and gzip Accept-Encoding.
        let received = server.received_requests().await.unwrap();
        let tv_req = received.iter().find(|r| r.url.path() == "/tv/200").unwrap();
        assert_eq!(
            tv_req.url.query(),
            Some(
                "append_to_response=aggregate_credits%2Calternative_titles%2Ccontent_ratings%2Cexternal_ids&language=en-US"
            )
        );
        assert!(
            tv_req
                .headers
                .get("accept-encoding")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.contains("gzip"))
        );

        let upcoming_req = received
            .iter()
            .find(|r| r.url.path() == "/movie/upcoming")
            .unwrap();
        assert_eq!(
            upcoming_req.url.query(),
            Some("language=en-US&page=2&region=US")
        );

        // Verify BCP-47 script/region casing and search query whitespace/lowercasing helpers.
        assert_eq!(normalize_bcp47_language("pt_br"), "pt-BR");
        assert_eq!(normalize_bcp47_language("zh-hant-tw"), "zh-Hant-TW");
        assert_eq!(normalize_bcp47_language("FR"), "fr");
        assert_eq!(normalize_region_code("gb"), "GB");
        assert_eq!(normalize_search_query("  Breaking   Bad  "), "breaking bad");
    }

    #[tokio::test]
    async fn conditional_etag_revalidation_discover_page_clamp_and_private_relay_bearer_token() {
        use wiremock::matchers::{header, query_param, query_param_is_missing};

        let server = MockServer::start().await;

        // 1. Conditional 304 when matching If-None-Match is sent with private relay Bearer token.
        Mock::given(method("GET"))
            .and(path("/movie/603"))
            .and(header("authorization", "Bearer private-relay-token"))
            .and(header("if-none-match", "W/\"1734795000-4821\""))
            .and(query_param_is_missing("api_key"))
            .respond_with(ResponseTemplate::new(304))
            .expect(1)
            .mount(&server)
            .await;

        // 2. Initial 200 OK returns weak ETag.
        Mock::given(method("GET"))
            .and(path("/movie/603"))
            .and(header("authorization", "Bearer private-relay-token"))
            .and(query_param_is_missing("api_key"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("etag", "W/\"1734795000-4821\"")
                    .set_body_json(serde_json::json!({
                        "id": 603,
                        "title": "The Matrix",
                        "release_date": "1999-03-31",
                        "status": "Released"
                    })),
            )
            .expect(1)
            .mount(&server)
            .await;

        // 3. Discover page > 100 is clamped to 100 (matching relay cache bound).
        Mock::given(method("GET"))
            .and(path("/discover/movie"))
            .and(query_param("page", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [{ "id": 603, "title": "The Matrix", "popularity": 99.0 }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        // 4. Keyless public relay (no bearer token) sends zero Authorization header.
        Mock::given(method("GET"))
            .and(path("/configuration"))
            .and(wiremock::matchers::header("accept", "application/json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "images": { "secure_base_url": "https://image.tmdb.org/t/p/" }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let private_relay = TmdbClient::new_relay(
            HttpClientFactory::new_default(),
            server.uri(),
            TmdbPreferences::default(),
        )
        .unwrap()
        .with_relay_bearer_token(Some(SecretString::from("private-relay-token".to_string())));

        let first = private_relay
            .movie_details_conditional(603, None)
            .await
            .unwrap();
        let captured_etag = match first {
            ConditionalFetch::Modified { value, etag } => {
                assert_eq!(value.title, "The Matrix");
                etag.expect("weak etag should be captured")
            }
            ConditionalFetch::NotModified => panic!("expected 200 Modified on first fetch"),
        };
        assert_eq!(captured_etag, "W/\"1734795000-4821\"");

        let second = private_relay
            .movie_details_conditional(603, Some(&captured_etag))
            .await
            .unwrap();
        assert!(matches!(second, ConditionalFetch::NotModified));

        let clamped = private_relay
            .fetch_discover_shelf("digital", 250)
            .await
            .unwrap();
        assert_eq!(clamped.len(), 1);

        let public_relay = TmdbClient::new_relay(
            HttpClientFactory::new_default(),
            server.uri(),
            TmdbPreferences::default(),
        )
        .unwrap();
        public_relay.test_connection().await.unwrap();

        let requests = server.received_requests().await.unwrap();
        let cfg_req = requests
            .iter()
            .find(|r| r.url.path() == "/configuration")
            .unwrap();
        assert!(
            !cfg_req.headers.contains_key("authorization"),
            "public keyless relay must not send Authorization header"
        );
    }

    #[tokio::test]
    async fn list_chart_and_discover_filter_endpoints_use_canonical_relay_params() {
        use marquee_domain::MediaType;
        use wiremock::matchers::{header, query_param, query_param_is_missing};

        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/list/8256478"))
            .and(header("accept", "application/json"))
            .and(query_param("language", "en-US"))
            .and(query_param_is_missing("page"))
            .and(query_param_is_missing("include_adult"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "8256478",
                "page": 1,
                "total_pages": 2,
                "items": [
                    { "id": 603, "media_type": "movie", "title": "The Matrix", "release_date": "1999-03-31", "vote_average": 8.2 },
                    { "id": 1396, "media_type": "tv", "name": "Breaking Bad", "first_air_date": "2008-01-20", "vote_average": 8.9 }
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/tv/on_the_air"))
            .and(query_param("language", "en-US"))
            .and(query_param("page", "2"))
            .and(query_param_is_missing("region"))
            .and(query_param_is_missing("include_adult"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "page": 2,
                "total_pages": 3,
                "results": [
                    { "id": 95396, "name": "Severance", "first_air_date": "2022-02-18", "vote_average": 8.4 }
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/discover/movie"))
            .and(query_param("language", "en-US"))
            .and(query_param("sort_by", "popularity.desc"))
            .and(query_param("with_companies", "41077"))
            .and(query_param_is_missing("page"))
            .and(query_param_is_missing("include_adult"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "page": 1,
                "total_pages": 1,
                "results": [
                    { "id": 545611, "title": "Everything Everywhere All at Once", "release_date": "2022-03-24", "vote_average": 7.8 }
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let relay = TmdbClient::new_relay(
            HttpClientFactory::new_default(),
            server.uri(),
            TmdbPreferences::default(),
        )
        .unwrap();

        let list_page = relay.fetch_list_page(8256478, 1).await.unwrap();
        assert_eq!(list_page.total_pages, 2);
        assert_eq!(list_page.items.len(), 2);
        assert_eq!(list_page.items[0].media_type, "movies");
        assert_eq!(list_page.items[1].media_type, "tv");

        let tv_chart = relay
            .fetch_chart_page(MediaType::Series, "on_the_air", 2)
            .await
            .unwrap();
        assert_eq!(tv_chart.page, 2);
        assert_eq!(tv_chart.items[0].tmdb_id, 95396);

        let company = relay
            .discover_by_filter_page(MediaType::Movie, "with_companies", 41077, 1)
            .await
            .unwrap();
        assert_eq!(company.items.len(), 1);
        assert_eq!(company.items[0].tmdb_id, 545611);

        let received = server.received_requests().await.unwrap();
        let discover_req = received
            .iter()
            .find(|r| r.url.path() == "/discover/movie")
            .unwrap();
        assert_eq!(
            discover_req.url.query(),
            Some("language=en-US&sort_by=popularity.desc&with_companies=41077")
        );

        // Legacy TMDB v3 `/list/{id}` responses omitting `total_pages` fall back to `item_count`,
        // using 20/page on page 1 and halting on partial final pages (page > 1 && len < 20).
        Mock::given(method("GET"))
            .and(path("/list/999"))
            .and(query_param("language", "en-US"))
            .and(query_param_is_missing("page"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "999",
                "item_count": 45,
                "items": [
                    { "id": 603, "media_type": "movie", "title": "The Matrix", "release_date": "1999-03-31" }
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/list/999"))
            .and(query_param("language", "en-US"))
            .and(query_param("page", "3"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "999",
                "page": 3,
                "item_count": 45,
                "items": [
                    { "id": 604, "media_type": "movie", "title": "The Matrix Reloaded", "release_date": "2003-05-15" }
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let legacy_p1 = relay.fetch_list_page(999, 1).await.unwrap();
        assert_eq!(legacy_p1.total_pages, 3);
        let legacy_p3 = relay.fetch_list_page(999, 3).await.unwrap();
        assert_eq!(
            legacy_p3.total_pages, 3,
            "partial final page (<20 items) must terminate at page_num instead of overestimating"
        );
    }
}
