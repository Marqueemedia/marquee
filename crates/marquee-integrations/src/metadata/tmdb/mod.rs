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
use crate::resilience::{ClassifiedHttpError, HttpResilience};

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

    /// Formats TMDB's `include_image_language` query value for direct API-key mode clearlogo fetches.
    pub(super) fn include_image_language_param(&self) -> String {
        let lang2 = self
            .preferences
            .language
            .split(['-', '_'])
            .next()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        match lang2.as_deref() {
            Some(l) if l != "en" => format!("{l},en,null"),
            _ => "en,null".to_string(),
        }
    }

    fn provider_label(&self) -> &'static str {
        if self.is_relay() {
            "tmdb_relay"
        } else {
            "tmdb"
        }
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
        let provider_label = self.provider_label();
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
            let status = res.status();
            let err = ClassifiedHttpError::from_status_and_headers(
                status,
                res.headers(),
                format!("TMDB {path} returned HTTP {status}"),
            );
            return Err(err.into());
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
        let res = send_with_resilience(&self.resilience, self.provider_label(), || {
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
            let status = res.status();
            let err = ClassifiedHttpError::from_status_and_headers(
                status,
                res.headers(),
                format!("TMDB {path} returned HTTP {status}"),
            );
            return Err(err.into());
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
        let res = send_with_resilience(&self.resilience, self.provider_label(), || {
            self.build_get(&client, &url)
        })
        .await
        .context("Failed to connect to TMDB")?;
        if !res.status().is_success() {
            let status = res.status();
            let err = ClassifiedHttpError::from_status_and_headers(
                status,
                res.headers(),
                format!("TMDB rejected the request (HTTP {status})"),
            );
            return Err(err.into());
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
mod tests;
