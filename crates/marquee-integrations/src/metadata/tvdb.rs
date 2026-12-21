//! TVDB v4 REST API client (`api4.thetvdb.com/v4`) for series metadata and paginated episodes.
//!
//! Owns `TvdbClient`, `TvdbTestOutcome`, `TvdbSeriesExtended`, and `TvdbEpisode` with JWT
//! authentication (project key or subscriber PIN). Does *not* own TMDB/TVMaze/anime metadata
//! (`metadata/{tmdb,tvmaze,anime}.rs`) or catalog persistence (`marquee-core::catalog`).
//! Invariants: caps episode pagination (`MAX_EPISODE_PAGES`, `MAX_SERIES_EPISODES`), uses `HttpResilience`, and keeps tokens in `SecretString`.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use utoipa::ToSchema;

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, SMALL_MAX_RESPONSE_BYTES, read_limited_json,
    redact_url_secrets, validate_base_url,
};
use crate::metadata::{deserialize_null_default, send_with_resilience};
use crate::resilience::HttpResilience;

pub const DEFAULT_TVDB_BASE_URL: &str = "https://api4.thetvdb.com/v4";

const TVDB_TIMEOUT: Duration = Duration::from_secs(15);
const TVDB_LOGIN_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_EPISODE_PAGES: usize = 50;
const MAX_SERIES_EPISODES: usize = 25_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct TvdbTestOutcome {
    pub ok: bool,
    /// `"user_pin"` when authenticated with a TVDB v4 Subscriber PIN, else `"project_key"`.
    pub mode: String,
    pub latency_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TvdbSeriesExtended {
    pub tvdb_id: i32,
    pub name: String,
    pub slug: Option<String>,
    pub overview: Option<String>,
    pub first_aired: Option<String>,
    pub last_aired: Option<String>,
    pub next_aired: Option<String>,
    pub status: Option<String>,
    pub year: Option<i32>,
    pub original_language: Option<String>,
    pub original_country: Option<String>,
    pub poster_url: Option<String>,
    pub imdb_id: Option<String>,
    pub tmdb_id: Option<i32>,
    pub aliases: Vec<String>,
    pub season_numbers: Vec<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TvdbEpisode {
    pub id: i64,
    pub season_number: i32,
    pub episode_number: i32,
    pub absolute_number: Option<i32>,
    pub title: Option<String>,
    pub overview: Option<String>,
    pub air_date: Option<String>,
    pub runtime_mins: Option<i32>,
    pub image_url: Option<String>,
}

#[derive(Deserialize)]
struct TvdbLoginResponse {
    data: Option<TvdbLoginData>,
}

#[derive(Deserialize)]
struct TvdbLoginData {
    token: Option<String>,
}

#[derive(Deserialize)]
struct TvdbSeriesExtendedResponse {
    data: Option<TvdbSeriesExtendedRaw>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TvdbSeriesExtendedRaw {
    id: i32,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    first_aired: Option<String>,
    #[serde(default)]
    last_aired: Option<String>,
    #[serde(default)]
    next_aired: Option<String>,
    #[serde(default)]
    status: Option<TvdbStatusRaw>,
    #[serde(default)]
    year: Option<TvdbYearRaw>,
    #[serde(default)]
    original_language: Option<String>,
    #[serde(default)]
    original_country: Option<String>,
    #[serde(default)]
    image: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    remote_ids: Vec<TvdbRemoteIdRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    aliases: Vec<TvdbAliasRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    seasons: Vec<TvdbSeasonRaw>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum TvdbYearRaw {
    Int(i32),
    Str(String),
}

impl TvdbYearRaw {
    fn as_year(&self) -> Option<i32> {
        match self {
            Self::Int(v) if *v > 0 => Some(*v),
            Self::Str(s) => s.trim().parse::<i32>().ok().filter(|&v| v > 0),
            _ => None,
        }
    }
}

#[derive(Deserialize)]
struct TvdbStatusRaw {
    name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TvdbRemoteIdRaw {
    id: Option<String>,
    #[serde(default)]
    source_name: Option<String>,
}

#[derive(Deserialize)]
struct TvdbAliasRaw {
    name: Option<String>,
}

#[derive(Deserialize)]
struct TvdbSeasonTypeRaw {
    #[serde(rename = "type", default)]
    kind: Option<String>,
}

#[derive(Deserialize)]
struct TvdbSeasonRaw {
    number: Option<i32>,
    #[serde(rename = "type", default)]
    season_type: Option<TvdbSeasonTypeRaw>,
}

#[derive(Deserialize)]
struct TvdbEpisodesResponse {
    data: Option<TvdbEpisodesDataRaw>,
    links: Option<TvdbLinksRaw>,
}

#[derive(Deserialize)]
struct TvdbEpisodesDataRaw {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    episodes: Vec<TvdbEpisodeRaw>,
}

#[derive(Deserialize)]
struct TvdbLinksRaw {
    next: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TvdbEpisodeRaw {
    id: i64,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    aired: Option<String>,
    #[serde(default)]
    runtime: Option<i32>,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    season_number: Option<i32>,
    #[serde(default)]
    number: Option<i32>,
    #[serde(default)]
    absolute_number: Option<i32>,
    #[serde(default)]
    image: Option<String>,
}

/// Hardened TVDB v4 client with instance-cached JWT tokens (`HttpClientFactory::cached_session_*`),
/// single-flight login lock, compare-and-invalidate 401 refresh, and `HttpResilience` retries.
#[derive(Clone)]
pub struct TvdbClient {
    http: HttpClientFactory,
    resilience: HttpResilience,
    base_url: String,
    api_key: SecretString,
    pin: Option<SecretString>,
    session_cache_key: String,
    login_lock: Arc<tokio::sync::Mutex<()>>,
}

impl std::fmt::Debug for TvdbClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TvdbClient")
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("has_pin", &self.pin.is_some())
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
            api_key,
            pin: clean_pin,
            session_cache_key,
            login_lock: Arc::new(tokio::sync::Mutex::new(())),
        })
    }

    pub fn with_resilience(mut self, resilience: HttpResilience) -> Self {
        self.resilience = resilience;
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    async fn login_locked(&self) -> Result<(String, u64)> {
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let url = format!("{}/login", self.base_url);
        let key = self.api_key.expose_secret().trim();
        let body = match &self.pin {
            Some(p) => serde_json::json!({
                "apikey": key,
                "pin": p.expose_secret().trim(),
            }),
            None => serde_json::json!({ "apikey": key }),
        };

        let started = Instant::now();
        let res = send_with_resilience(&self.resilience, "tvdb", || {
            client.post(&url).timeout(TVDB_LOGIN_TIMEOUT).json(&body)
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
            .cached_session_put(self.session_cache_key.clone(), token.clone())
            .await;

        Ok((token, latency_ms))
    }

    async fn token(&self) -> Result<String> {
        if let Some(cached) = self.http.cached_session_get(&self.session_cache_key).await {
            return Ok(cached);
        }
        let _guard = self.login_lock.lock().await;
        if let Some(cached) = self.http.cached_session_get(&self.session_cache_key).await {
            return Ok(cached);
        }
        Ok(self.login_locked().await?.0)
    }

    async fn authorized_get<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<Option<T>> {
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let url = format!("{}{}", self.base_url, path);

        for attempt in 0..2 {
            let token = self.token().await?;
            let res = send_with_resilience(&self.resilience, "tvdb", || {
                let mut req = client.get(&url).bearer_auth(&token).timeout(TVDB_TIMEOUT);
                if !query.is_empty() {
                    req = req.query(query);
                }
                req
            })
            .await
            .context("TVDB v4 API request failed")?;

            if res.status() == StatusCode::UNAUTHORIZED && attempt == 0 {
                let _guard = self.login_lock.lock().await;
                self.http
                    .cached_session_invalidate_if_matches(&self.session_cache_key, &token)
                    .await;
                continue;
            }
            if res.status() == StatusCode::NOT_FOUND {
                return Ok(None);
            }
            if !res.status().is_success() {
                bail!("TVDB v4 {} returned HTTP {}", path, res.status());
            }

            let parsed: T = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
                .await
                .with_context(|| format!("Invalid TVDB v4 JSON from {path}"))?;
            return Ok(Some(parsed));
        }

        bail!("TVDB v4 authentication failed after JWT refresh")
    }

    /// Verify TVDB v4 credentials via `POST /login` (supports both project key and subscriber PIN).
    pub async fn test_connection(&self) -> Result<TvdbTestOutcome> {
        let _guard = self.login_lock.lock().await;
        self.http
            .cached_session_invalidate(&self.session_cache_key)
            .await;
        let (_token, latency_ms) = self.login_locked().await?;
        Ok(TvdbTestOutcome {
            ok: true,
            mode: if self.pin.is_some() {
                "user_pin".to_string()
            } else {
                "project_key".to_string()
            },
            latency_ms,
        })
    }

    pub async fn series_extended(&self, tvdb_id: i32) -> Result<Option<TvdbSeriesExtended>> {
        if tvdb_id <= 0 {
            return Ok(None);
        }
        let path = format!("/series/{tvdb_id}/extended");
        let Some(resp): Option<TvdbSeriesExtendedResponse> =
            self.authorized_get(&path, &[]).await?
        else {
            return Ok(None);
        };
        let Some(raw) = resp.data else {
            return Ok(None);
        };

        let mut imdb_id = None;
        let mut tmdb_id = None;
        for rem in &raw.remote_ids {
            let Some(val) = rem.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            let source = rem
                .source_name
                .as_deref()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let is_tt_imdb = val.len() > 2
                && val.starts_with("tt")
                && val[2..].bytes().all(|b| b.is_ascii_digit());
            if imdb_id.is_none() && (source == "imdb" || is_tt_imdb) {
                imdb_id = Some(val.to_string());
            } else if tmdb_id.is_none()
                && (source == "themoviedb.com" || source == "tmdb")
                && let Ok(parsed) = val.parse::<i32>()
                && parsed > 0
            {
                tmdb_id = Some(parsed);
            }
        }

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

        let mut aliases = Vec::new();
        for a in raw.aliases {
            if let Some(name) = a.name.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
                && !aliases.iter().any(|e: &String| e.eq_ignore_ascii_case(&name))
            {
                aliases.push(name);
            }
        }

        let official_seasons: Vec<i32> = raw
            .seasons
            .iter()
            .filter(|s| {
                s.season_type
                    .as_ref()
                    .and_then(|t| t.kind.as_deref())
                    .is_some_and(|k| k.eq_ignore_ascii_case("official"))
            })
            .filter_map(|s| s.number)
            .collect();
        let mut season_numbers: Vec<i32> = if official_seasons.is_empty() {
            raw.seasons.into_iter().filter_map(|s| s.number).collect()
        } else {
            official_seasons
        };
        season_numbers.sort_unstable();
        season_numbers.dedup();

        Ok(Some(TvdbSeriesExtended {
            tvdb_id: raw.id,
            name: raw.name.unwrap_or_default(),
            slug: raw.slug.filter(|s| !s.trim().is_empty()),
            overview: raw.overview.filter(|s| !s.trim().is_empty()),
            first_aired: raw.first_aired.filter(|s| !s.trim().is_empty()),
            last_aired: raw.last_aired.filter(|s| !s.trim().is_empty()),
            next_aired: raw.next_aired.filter(|s| !s.trim().is_empty()),
            status: raw
                .status
                .and_then(|s| s.name)
                .filter(|s| !s.trim().is_empty()),
            year,
            original_language: raw
                .original_language
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty()),
            original_country: raw
                .original_country
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty()),
            poster_url: raw.image.filter(|s| !s.trim().is_empty()),
            imdb_id,
            tmdb_id,
            aliases,
            season_numbers,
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

    pub async fn series_episodes_in_language(
        &self,
        tvdb_id: i32,
        season_type: &str,
        lang: Option<&str>,
    ) -> Result<Vec<TvdbEpisode>> {
        if tvdb_id <= 0 {
            return Ok(Vec::new());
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
        let mut active_path = match &clean_lang {
            Some(l) => format!("{fallback_path}/{l}"),
            None => fallback_path.clone(),
        };

        let mut episodes = Vec::new();
        let mut seen_ids = HashSet::new();
        for page in 0..MAX_EPISODE_PAGES {
            let query = [("page", page.to_string())];
            let mut resp_opt: Option<TvdbEpisodesResponse> =
                self.authorized_get(&active_path, &query).await?;
            if resp_opt.is_none() && page == 0 && active_path != fallback_path {
                active_path = fallback_path.clone();
                resp_opt = self.authorized_get(&active_path, &query).await?;
            }
            let Some(resp) = resp_opt else {
                break;
            };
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
                    image_url: ep.image.filter(|s| !s.trim().is_empty()),
                });
                added_this_page += 1;
                if episodes.len() >= MAX_SERIES_EPISODES {
                    break;
                }
            }
            if added_this_page == 0
                || episodes.len() >= MAX_SERIES_EPISODES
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
        Ok(episodes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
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
}
