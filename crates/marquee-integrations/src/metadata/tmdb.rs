use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use reqwest::StatusCode;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use marquee_domain::MediaType;

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, read_limited_json, redact_url_secrets,
    validate_base_url,
};
use crate::metadata::{
    MetadataProvider, MetadataSearchResult, deserialize_null_default, send_with_resilience,
};
use crate::resilience::HttpResilience;

pub const DEFAULT_TMDB_BASE_URL: &str = "https://api.themoviedb.org/3";
pub const DEFAULT_TMDB_LANGUAGE: &str = "en-US";
pub const DEFAULT_TMDB_REGION: &str = "US";
pub const TMDB_IMAGE_BASE: &str = "https://image.tmdb.org/t/p/w500";
pub const TMDB_BACKDROP_BASE: &str = "https://image.tmdb.org/t/p/w1280";

const TMDB_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TmdbPreferences {
    pub language: String,
    pub region: String,
    pub include_adult: bool,
}

impl Default for TmdbPreferences {
    fn default() -> Self {
        Self {
            language: DEFAULT_TMDB_LANGUAGE.to_string(),
            region: DEFAULT_TMDB_REGION.to_string(),
            include_adult: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct TmdbTestOutcome {
    pub ok: bool,
    pub token_type: String,
    pub latency_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TmdbSearchResult {
    pub tmdb_id: i32,
    pub title: String,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    #[serde(default)]
    pub vote_average: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TmdbMultiSearchResult {
    pub tmdb_id: i32,
    pub media_type: String,
    pub title: String,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    #[serde(default)]
    pub vote_average: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TmdbMovieDetails {
    pub tmdb_id: i32,
    pub imdb_id: Option<String>,
    pub title: String,
    #[serde(default)]
    pub original_title: Option<String>,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub status: String,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub runtime_mins: Option<i32>,
    pub genres: Vec<String>,
    pub content_rating: Option<String>,
    pub original_language: Option<String>,
    pub in_cinemas_date: Option<String>,
    pub digital_release_date: Option<String>,
    pub physical_release_date: Option<String>,
    pub collection_tmdb_id: Option<i32>,
    pub collection_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TmdbSeasonSummary {
    pub season_number: i32,
    pub name: Option<String>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub air_date: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TmdbEpisodeSummary {
    pub season_number: i32,
    pub episode_number: i32,
    pub title: Option<String>,
    pub overview: Option<String>,
    pub air_date: Option<String>,
    pub runtime_mins: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TmdbTvDetails {
    pub tmdb_id: i32,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub title: String,
    #[serde(default)]
    pub original_name: Option<String>,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub status: String,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub runtime_mins: Option<i32>,
    pub genres: Vec<String>,
    pub content_rating: Option<String>,
    pub original_language: Option<String>,
    pub network_name: Option<String>,
    pub seasons: Vec<TmdbSeasonSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TmdbCollectionPart {
    pub tmdb_id: i32,
    pub title: String,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub release_date: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TmdbCollectionDetails {
    pub tmdb_id: i32,
    pub title: String,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub parts: Vec<TmdbCollectionPart>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TmdbEpisodeGroupSummary {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub group_type: i32,
    pub group_type_label: String,
    pub episode_count: i32,
    pub group_count: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TmdbEpisodeGroupSeason {
    pub order: i32,
    pub name: String,
    pub episodes: Vec<TmdbEpisodeSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TmdbEpisodeGroupDetails {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub group_type: i32,
    pub group_type_label: String,
    pub groups: Vec<TmdbEpisodeGroupSeason>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
pub struct TmdbDiscoverEntry {
    pub tmdb_id: i32,
    /// `"movies"` | `"tv"`
    pub media_type: String,
    pub title: String,
    pub year: Option<i32>,
    pub release_date: Option<String>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub vote_average: Option<f64>,
    pub popularity: f64,
}

pub fn episode_group_type_label(group_type: i32) -> &'static str {
    match group_type {
        1 => "Original Air Date",
        2 => "Absolute",
        3 => "DVD",
        4 => "Digital",
        5 => "Story Arc",
        6 => "Production",
        7 => "TV",
        _ => "Custom",
    }
}

#[derive(Deserialize)]
struct TmdbPagedMovies {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    results: Vec<TmdbMovieRaw>,
}

#[derive(Deserialize)]
struct TmdbMovieRaw {
    id: i32,
    title: String,
    release_date: Option<String>,
    overview: Option<String>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
    vote_average: Option<f64>,
}

#[derive(Deserialize)]
struct TmdbPagedTv {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    results: Vec<TmdbTvRaw>,
}

#[derive(Deserialize)]
struct TmdbTvRaw {
    id: i32,
    name: String,
    first_air_date: Option<String>,
    overview: Option<String>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
    vote_average: Option<f64>,
}

#[derive(Deserialize)]
struct TmdbPagedMulti {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    results: Vec<TmdbMultiRaw>,
}

#[derive(Deserialize)]
struct TmdbMultiRaw {
    id: i32,
    media_type: Option<String>,
    title: Option<String>,
    name: Option<String>,
    release_date: Option<String>,
    first_air_date: Option<String>,
    overview: Option<String>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
    vote_average: Option<f64>,
}

#[derive(Deserialize)]
struct TmdbGenre {
    name: String,
}

#[derive(Default, Deserialize)]
struct TmdbExternalIds {
    imdb_id: Option<String>,
    tvdb_id: Option<i32>,
}

#[derive(Default, Deserialize)]
struct TmdbReleaseDatesWrapper {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    results: Vec<TmdbReleaseCountry>,
}

#[derive(Deserialize)]
struct TmdbReleaseCountry {
    iso_3166_1: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    release_dates: Vec<TmdbReleaseEntry>,
}

#[derive(Deserialize)]
struct TmdbReleaseEntry {
    certification: Option<String>,
    release_date: Option<String>,
    #[serde(rename = "type")]
    release_type: Option<i32>,
}

#[derive(Deserialize)]
struct TmdbCollectionRaw {
    id: i32,
    name: String,
}

#[derive(Deserialize)]
struct TmdbCollectionDetailRaw {
    id: i32,
    name: String,
    overview: Option<String>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    parts: Vec<TmdbMovieRaw>,
}

#[derive(Deserialize)]
struct TmdbMovieDetailRaw {
    id: i32,
    title: String,
    #[serde(default)]
    original_title: Option<String>,
    release_date: Option<String>,
    overview: Option<String>,
    status: Option<String>,
    original_language: Option<String>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
    runtime: Option<i32>,
    imdb_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    genres: Vec<TmdbGenre>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    external_ids: TmdbExternalIds,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    release_dates: TmdbReleaseDatesWrapper,
    belongs_to_collection: Option<TmdbCollectionRaw>,
}

#[derive(Default, Deserialize)]
struct TmdbContentRatingsWrapper {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    results: Vec<TmdbContentRatingEntry>,
}

#[derive(Deserialize)]
struct TmdbContentRatingEntry {
    iso_3166_1: String,
    rating: Option<String>,
}

#[derive(Deserialize)]
struct TmdbSeasonRaw {
    season_number: i32,
    name: Option<String>,
    overview: Option<String>,
    poster_path: Option<String>,
    air_date: Option<String>,
}

#[derive(Deserialize)]
struct TmdbTvDetailRaw {
    id: i32,
    name: String,
    #[serde(default)]
    original_name: Option<String>,
    first_air_date: Option<String>,
    overview: Option<String>,
    status: Option<String>,
    original_language: Option<String>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    episode_run_time: Vec<i32>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    genres: Vec<TmdbGenre>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    networks: Vec<TmdbGenre>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    external_ids: TmdbExternalIds,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    content_ratings: TmdbContentRatingsWrapper,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    seasons: Vec<TmdbSeasonRaw>,
}

#[derive(Deserialize)]
struct TmdbSeasonDetailRaw {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    episodes: Vec<TmdbEpisodeRaw>,
}

#[derive(Deserialize)]
struct TmdbEpisodeRaw {
    season_number: Option<i32>,
    episode_number: i32,
    name: Option<String>,
    overview: Option<String>,
    air_date: Option<String>,
    runtime: Option<i32>,
}

#[derive(Deserialize)]
struct TmdbFindResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    movie_results: Vec<TmdbMultiRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    tv_results: Vec<TmdbMultiRaw>,
}

#[derive(Deserialize)]
struct TmdbEpisodeGroupsResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    results: Vec<TmdbEpisodeGroupRaw>,
}

#[derive(Deserialize)]
struct TmdbEpisodeGroupRaw {
    id: String,
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(rename = "type", default, deserialize_with = "deserialize_null_default")]
    group_type: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    episode_count: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    group_count: i32,
}

#[derive(Deserialize)]
struct TmdbEpisodeGroupDetailRaw {
    id: String,
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(rename = "type", default, deserialize_with = "deserialize_null_default")]
    group_type: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    groups: Vec<TmdbEpisodeGroupBucketRaw>,
}

#[derive(Deserialize)]
struct TmdbEpisodeGroupBucketRaw {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    order: i32,
    name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    episodes: Vec<TmdbEpisodeGroupItemRaw>,
}

#[derive(Deserialize)]
struct TmdbEpisodeGroupItemRaw {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    order: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    episode_number: i32,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    air_date: Option<String>,
    #[serde(default)]
    runtime: Option<i32>,
}

#[derive(Debug, Deserialize)]
struct TmdbDiscoverPaged {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    results: Vec<TmdbDiscoverRaw>,
}

#[derive(Debug, Deserialize)]
struct TmdbDiscoverRaw {
    id: i32,
    media_type: Option<String>,
    title: Option<String>,
    name: Option<String>,
    release_date: Option<String>,
    first_air_date: Option<String>,
    overview: Option<String>,
    poster_path: Option<String>,
    backdrop_path: Option<String>,
    vote_average: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    popularity: f64,
}

/// Hardened TMDB v3/v4 client with SSRF validation, 429 Retry-After backoff, and bounded JSON parsing.
#[derive(Clone)]
pub struct TmdbClient {
    http: HttpClientFactory,
    resilience: HttpResilience,
    base_url: String,
    api_key: SecretString,
    preferences: TmdbPreferences,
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
            api_key,
            preferences,
        })
    }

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

    fn normalized_token(&self) -> &str {
        let trimmed = self.api_key.expose_secret().trim();
        let bytes = trimmed.as_bytes();
        if bytes.len() > 7 && bytes[..7].eq_ignore_ascii_case(b"bearer ") {
            trimmed[7..].trim()
        } else {
            trimmed
        }
    }

    fn is_v4_bearer(&self) -> bool {
        let token = self.normalized_token();
        token.len() > 60 && token.contains('.')
    }

    fn token_type_label(&self) -> &'static str {
        if self.is_v4_bearer() {
            "v4_bearer"
        } else {
            "v3_api_key"
        }
    }

    fn build_get(&self, client: &reqwest::Client, url: &str) -> reqwest::RequestBuilder {
        let token = self.normalized_token();
        let req = client.get(url).timeout(TMDB_TIMEOUT);
        if self.is_v4_bearer() {
            req.bearer_auth(token)
        } else {
            req.query(&[("api_key", token)])
        }
    }

    async fn get_json<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
        context_msg: &str,
    ) -> Result<T> {
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let url = format!("{}{}", self.base_url, path);
        let res = send_with_resilience(&self.resilience, "tmdb", || {
            let mut req = self.build_get(&client, &url);
            if !query.is_empty() {
                req = req.query(query);
            }
            req
        })
        .await
        .with_context(|| context_msg.to_string())?;

        if !res.status().is_success() {
            bail!("TMDB {} returned HTTP {}", path, res.status());
        }
        read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .with_context(|| format!("Invalid TMDB JSON from {path}"))
    }

    pub async fn test_connection(&self) -> Result<TmdbTestOutcome> {
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let url = format!("{}/configuration", self.base_url);
        let started = Instant::now();
        let res = send_with_resilience(&self.resilience, "tmdb", || self.build_get(&client, &url))
            .await
            .context("Failed to connect to TMDB")?;
        if !res.status().is_success() {
            bail!("TMDB rejected the API key (HTTP {})", res.status());
        }
        Ok(TmdbTestOutcome {
            ok: true,
            token_type: self.token_type_label().to_string(),
            latency_ms: started.elapsed().as_millis() as u64,
        })
    }

    pub async fn search_movie(
        &self,
        query: &str,
        year: Option<i32>,
    ) -> Result<Vec<TmdbSearchResult>> {
        let adult = bool_str(self.preferences.include_adult);
        let year_str = year.map(|y| y.to_string());
        let mut params = vec![
            ("query", query),
            ("language", self.preferences.language.as_str()),
            ("region", self.preferences.region.as_str()),
            ("include_adult", adult),
        ];
        if let Some(ref y) = year_str {
            params.push(("year", y.as_str()));
        }
        let data: TmdbPagedMovies = self
            .get_json("/search/movie", &params, "TMDB movie search failed")
            .await?;

        Ok(data
            .results
            .into_iter()
            .map(|m| TmdbSearchResult {
                tmdb_id: m.id,
                title: m.title,
                year: parse_year(m.release_date.as_deref()),
                overview: non_empty(m.overview),
                poster_url: image_url(TMDB_IMAGE_BASE, m.poster_path),
                backdrop_url: image_url(TMDB_BACKDROP_BASE, m.backdrop_path),
                vote_average: m.vote_average.filter(|&v| v.is_finite() && v > 0.0),
            })
            .collect())
    }

    pub async fn search_tv(
        &self,
        query: &str,
        year: Option<i32>,
    ) -> Result<Vec<TmdbSearchResult>> {
        let adult = bool_str(self.preferences.include_adult);
        let year_str = year.map(|y| y.to_string());
        let mut params = vec![
            ("query", query),
            ("language", self.preferences.language.as_str()),
            ("include_adult", adult),
        ];
        if let Some(ref y) = year_str {
            params.push(("first_air_date_year", y.as_str()));
        }
        let data: TmdbPagedTv = self
            .get_json("/search/tv", &params, "TMDB TV search failed")
            .await?;

        Ok(data
            .results
            .into_iter()
            .map(|t| TmdbSearchResult {
                tmdb_id: t.id,
                title: t.name,
                year: parse_year(t.first_air_date.as_deref()),
                overview: non_empty(t.overview),
                poster_url: image_url(TMDB_IMAGE_BASE, t.poster_path),
                backdrop_url: image_url(TMDB_BACKDROP_BASE, t.backdrop_path),
                vote_average: t.vote_average.filter(|&v| v.is_finite() && v > 0.0),
            })
            .collect())
    }

    pub async fn search_multi(&self, query: &str) -> Result<Vec<TmdbMultiSearchResult>> {
        let adult = bool_str(self.preferences.include_adult);
        let params = [
            ("query", query),
            ("language", self.preferences.language.as_str()),
            ("include_adult", adult),
        ];
        let data: TmdbPagedMulti = self
            .get_json("/search/multi", &params, "TMDB multi search failed")
            .await?;

        Ok(data
            .results
            .into_iter()
            .filter_map(|item| {
                let media_type = match item.media_type.as_deref() {
                    Some("movie") => "movies",
                    Some("tv") => "tv",
                    _ => return None,
                };
                let title = match media_type {
                    "movies" => non_empty_trimmed(item.title)
                        .or_else(|| non_empty_trimmed(item.name))?,
                    _ => non_empty_trimmed(item.name)
                        .or_else(|| non_empty_trimmed(item.title))?,
                };
                let date = match media_type {
                    "movies" => item.release_date.as_deref(),
                    _ => item.first_air_date.as_deref(),
                };
                Some(TmdbMultiSearchResult {
                    tmdb_id: item.id,
                    media_type: media_type.to_string(),
                    title,
                    year: parse_year(date),
                    overview: non_empty(item.overview),
                    poster_url: image_url(TMDB_IMAGE_BASE, item.poster_path),
                    backdrop_url: image_url(TMDB_BACKDROP_BASE, item.backdrop_path),
                    vote_average: item.vote_average.filter(|&v| v.is_finite() && v > 0.0),
                })
            })
            .collect())
    }

    pub async fn movie_details(&self, tmdb_id: i32) -> Result<TmdbMovieDetails> {
        if tmdb_id <= 0 {
            bail!("Invalid TMDB movie ID {tmdb_id}");
        }
        let path = format!("/movie/{tmdb_id}");
        let params = [
            ("append_to_response", "external_ids,release_dates"),
            ("language", self.preferences.language.as_str()),
        ];
        let raw: TmdbMovieDetailRaw = self
            .get_json(&path, &params, "TMDB movie details failed")
            .await?;

        let extract_movie_cert = |c: &TmdbReleaseCountry| {
            c.release_dates
                .iter()
                .filter_map(|r| r.certification.as_deref())
                .map(str::trim)
                .find(|s| !s.is_empty())
                .map(str::to_string)
        };
        let content_rating = raw
            .release_dates
            .results
            .iter()
            .find(|c| c.iso_3166_1.eq_ignore_ascii_case(&self.preferences.region))
            .and_then(extract_movie_cert)
            .or_else(|| {
                raw.release_dates
                    .results
                    .iter()
                    .find(|c| c.iso_3166_1 == "US")
                    .and_then(extract_movie_cert)
            })
            .or_else(|| raw.release_dates.results.iter().find_map(extract_movie_cert));

        // Filter whitespace/empty BEFORE .or_else() so `external_ids.imdb_id: ""` falls back cleanly.
        let imdb_id = non_empty_trimmed(raw.external_ids.imdb_id)
            .or_else(|| non_empty_trimmed(raw.imdb_id));

        let mut in_cinemas_date: Option<String> = None;
        let mut digital_release_date: Option<String> = None;
        let mut physical_release_date: Option<String> = None;

        for country in &raw.release_dates.results {
            for entry in &country.release_dates {
                let Some(date_str) = entry
                    .release_date
                    .as_deref()
                    .and_then(|d| d.get(0..10))
                    .filter(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").is_ok())
                else {
                    continue;
                };
                match entry.release_type {
                    Some(2 | 3)
                        if in_cinemas_date
                            .as_deref()
                            .is_none_or(|cur| date_str < cur) =>
                    {
                        in_cinemas_date = Some(date_str.to_string());
                    }
                    Some(4)
                        if digital_release_date
                            .as_deref()
                            .is_none_or(|cur| date_str < cur) =>
                    {
                        digital_release_date = Some(date_str.to_string());
                    }
                    Some(5)
                        if physical_release_date
                            .as_deref()
                            .is_none_or(|cur| date_str < cur) =>
                    {
                        physical_release_date = Some(date_str.to_string());
                    }
                    _ => {}
                }
            }
        }
        if in_cinemas_date.is_none() {
            in_cinemas_date = raw
                .release_date
                .as_deref()
                .and_then(|d| d.get(0..10))
                .filter(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").is_ok())
                .map(str::to_string);
        }

        Ok(TmdbMovieDetails {
            tmdb_id: raw.id,
            imdb_id,
            title: raw.title,
            original_title: non_empty_trimmed(raw.original_title),
            year: parse_year(raw.release_date.as_deref()),
            overview: non_empty(raw.overview),
            status: normalize_status(raw.status.as_deref()),
            poster_url: image_url(TMDB_IMAGE_BASE, raw.poster_path),
            backdrop_url: image_url(TMDB_BACKDROP_BASE, raw.backdrop_path),
            runtime_mins: raw.runtime.filter(|&r| r > 0),
            genres: raw.genres.into_iter().map(|g| g.name).collect(),
            content_rating,
            original_language: non_empty_trimmed(raw.original_language)
                .map(|s| s.to_ascii_lowercase()),
            in_cinemas_date,
            digital_release_date,
            physical_release_date,
            collection_tmdb_id: raw.belongs_to_collection.as_ref().map(|c| c.id),
            collection_name: raw.belongs_to_collection.map(|c| c.name),
        })
    }

    pub async fn tv_details(&self, tmdb_id: i32) -> Result<TmdbTvDetails> {
        if tmdb_id <= 0 {
            bail!("Invalid TMDB TV ID {tmdb_id}");
        }
        let path = format!("/tv/{tmdb_id}");
        let params = [
            ("append_to_response", "external_ids,content_ratings"),
            ("language", self.preferences.language.as_str()),
        ];
        let raw: TmdbTvDetailRaw = self
            .get_json(&path, &params, "TMDB TV details failed")
            .await?;

        let content_rating = raw
            .content_ratings
            .results
            .iter()
            .find(|c| c.iso_3166_1.eq_ignore_ascii_case(&self.preferences.region))
            .and_then(|c| c.rating.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                raw.content_ratings
                    .results
                    .iter()
                    .find(|c| c.iso_3166_1 == "US")
                    .and_then(|c| c.rating.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .or_else(|| {
                raw.content_ratings
                    .results
                    .iter()
                    .filter_map(|c| c.rating.as_deref())
                    .map(str::trim)
                    .find(|s| !s.is_empty())
                    .map(str::to_string)
            });

        Ok(TmdbTvDetails {
            tmdb_id: raw.id,
            tvdb_id: raw.external_ids.tvdb_id.filter(|&id| id > 0),
            imdb_id: non_empty_trimmed(raw.external_ids.imdb_id),
            title: raw.name,
            original_name: non_empty_trimmed(raw.original_name),
            year: parse_year(raw.first_air_date.as_deref()),
            overview: non_empty(raw.overview),
            status: normalize_status(raw.status.as_deref()),
            poster_url: image_url(TMDB_IMAGE_BASE, raw.poster_path),
            backdrop_url: image_url(TMDB_BACKDROP_BASE, raw.backdrop_path),
            runtime_mins: raw.episode_run_time.into_iter().find(|&r| r > 0),
            genres: raw.genres.into_iter().map(|g| g.name).collect(),
            content_rating,
            original_language: non_empty_trimmed(raw.original_language)
                .map(|s| s.to_ascii_lowercase()),
            network_name: raw
                .networks
                .into_iter()
                .find_map(|n| non_empty_trimmed(Some(n.name))),
            seasons: raw
                .seasons
                .into_iter()
                .map(|s| TmdbSeasonSummary {
                    season_number: s.season_number,
                    name: non_empty(s.name),
                    overview: non_empty(s.overview),
                    poster_url: image_url(TMDB_IMAGE_BASE, s.poster_path),
                    air_date: non_empty(s.air_date),
                })
                .collect(),
        })
    }

    pub async fn tv_season_episodes(
        &self,
        tmdb_id: i32,
        season_number: i32,
    ) -> Result<Vec<TmdbEpisodeSummary>> {
        if tmdb_id <= 0 || season_number < 0 {
            bail!("Invalid TMDB season lookup ({tmdb_id}, S{season_number})");
        }
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let path = format!("/tv/{tmdb_id}/season/{season_number}");
        let url = format!("{}{}", self.base_url, path);
        let res = send_with_resilience(&self.resilience, "tmdb", || {
            self.build_get(&client, &url)
                .query(&[("language", self.preferences.language.as_str())])
        })
        .await
        .context("TMDB season episodes failed")?;

        if res.status() == StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        if !res.status().is_success() {
            bail!("TMDB {} returned HTTP {}", path, res.status());
        }
        let raw: TmdbSeasonDetailRaw = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .with_context(|| format!("Invalid TMDB JSON from {path}"))?;

        Ok(raw
            .episodes
            .into_iter()
            .map(|e| TmdbEpisodeSummary {
                season_number: e.season_number.unwrap_or(season_number),
                episode_number: e.episode_number,
                title: non_empty(e.name),
                overview: non_empty(e.overview),
                air_date: non_empty(e.air_date),
                runtime_mins: e.runtime.filter(|&r| r > 0),
            })
            .collect())
    }

    pub async fn collection_details(
        &self,
        collection_tmdb_id: i32,
    ) -> Result<TmdbCollectionDetails> {
        if collection_tmdb_id <= 0 {
            bail!("Invalid TMDB collection ID {collection_tmdb_id}");
        }
        let path = format!("/collection/{collection_tmdb_id}");
        let params = [("language", self.preferences.language.as_str())];
        let raw: TmdbCollectionDetailRaw = self
            .get_json(&path, &params, "TMDB collection details failed")
            .await?;

        let mut parts: Vec<TmdbCollectionPart> = raw
            .parts
            .into_iter()
            .map(|p| TmdbCollectionPart {
                tmdb_id: p.id,
                title: p.title,
                year: parse_year(p.release_date.as_deref()),
                overview: non_empty(p.overview),
                poster_url: image_url(TMDB_IMAGE_BASE, p.poster_path),
                release_date: non_empty(p.release_date),
            })
            .collect();
        parts.sort_by(|a, b| {
            a.year
                .unwrap_or(9999)
                .cmp(&b.year.unwrap_or(9999))
                .then_with(|| a.title.cmp(&b.title))
        });

        Ok(TmdbCollectionDetails {
            tmdb_id: raw.id,
            title: raw.name,
            overview: non_empty(raw.overview),
            poster_url: image_url(TMDB_IMAGE_BASE, raw.poster_path),
            backdrop_url: image_url(TMDB_BACKDROP_BASE, raw.backdrop_path),
            parts,
        })
    }

    pub async fn find_tv_by_tvdb_id(&self, tvdb_id: i32) -> Result<Option<TmdbSearchResult>> {
        if tvdb_id <= 0 {
            return Ok(None);
        }
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let url = format!("{}/find/{tvdb_id}", self.base_url);
        let res = send_with_resilience(&self.resilience, "tmdb", || {
            self.build_get(&client, &url).query(&[
                ("external_source", "tvdb_id"),
                ("language", self.preferences.language.as_str()),
            ])
        })
        .await
        .context("TMDB find by TVDB ID failed")?;

        if res.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !res.status().is_success() {
            bail!("TMDB find/{tvdb_id} returned HTTP {}", res.status());
        }

        let raw: TmdbFindResponse = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .context("Invalid TMDB find JSON")?;

        Ok(raw.tv_results.into_iter().next().map(|r| {
            let title = non_empty_trimmed(r.name)
                .or_else(|| non_empty_trimmed(r.title))
                .unwrap_or_default();
            let year = parse_year(r.first_air_date.as_deref().or(r.release_date.as_deref()));
            TmdbSearchResult {
                tmdb_id: r.id,
                title,
                year,
                overview: non_empty(r.overview),
                poster_url: image_url(TMDB_IMAGE_BASE, r.poster_path),
                backdrop_url: image_url(TMDB_BACKDROP_BASE, r.backdrop_path),
                vote_average: r.vote_average.filter(|&v| v.is_finite() && v > 0.0),
            }
        }))
    }

    pub async fn find_movie_by_imdb_id(&self, imdb_id: &str) -> Result<Option<TmdbSearchResult>> {
        let clean = imdb_id.trim();
        if clean.is_empty()
            || !clean
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Ok(None);
        }
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let url = format!("{}/find/{clean}", self.base_url);
        let res = send_with_resilience(&self.resilience, "tmdb", || {
            self.build_get(&client, &url).query(&[
                ("external_source", "imdb_id"),
                ("language", self.preferences.language.as_str()),
            ])
        })
        .await
        .context("TMDB find movie by IMDb ID failed")?;

        if res.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !res.status().is_success() {
            bail!("TMDB find/{clean} returned HTTP {}", res.status());
        }

        let raw: TmdbFindResponse = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .context("Invalid TMDB find JSON")?;

        Ok(raw.movie_results.into_iter().next().map(|r| {
            let title = non_empty_trimmed(r.title)
                .or_else(|| non_empty_trimmed(r.name))
                .unwrap_or_default();
            let year = parse_year(r.release_date.as_deref().or(r.first_air_date.as_deref()));
            TmdbSearchResult {
                tmdb_id: r.id,
                title,
                year,
                overview: non_empty(r.overview),
                poster_url: image_url(TMDB_IMAGE_BASE, r.poster_path),
                backdrop_url: image_url(TMDB_BACKDROP_BASE, r.backdrop_path),
                vote_average: r.vote_average.filter(|&v| v.is_finite() && v > 0.0),
            }
        }))
    }

    pub async fn find_tv_by_imdb_id(&self, imdb_id: &str) -> Result<Option<TmdbSearchResult>> {
        let clean = imdb_id.trim();
        if clean.is_empty()
            || !clean
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Ok(None);
        }
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let url = format!("{}/find/{clean}", self.base_url);
        let res = send_with_resilience(&self.resilience, "tmdb", || {
            self.build_get(&client, &url).query(&[
                ("external_source", "imdb_id"),
                ("language", self.preferences.language.as_str()),
            ])
        })
        .await
        .context("TMDB find TV by IMDb ID failed")?;

        if res.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !res.status().is_success() {
            bail!("TMDB find/{clean} returned HTTP {}", res.status());
        }

        let raw: TmdbFindResponse = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .context("Invalid TMDB find JSON")?;

        Ok(raw.tv_results.into_iter().next().map(|r| {
            let title = non_empty_trimmed(r.name)
                .or_else(|| non_empty_trimmed(r.title))
                .unwrap_or_default();
            let year = parse_year(r.first_air_date.as_deref().or(r.release_date.as_deref()));
            TmdbSearchResult {
                tmdb_id: r.id,
                title,
                year,
                overview: non_empty(r.overview),
                poster_url: image_url(TMDB_IMAGE_BASE, r.poster_path),
                backdrop_url: image_url(TMDB_BACKDROP_BASE, r.backdrop_path),
                vote_average: r.vote_average.filter(|&v| v.is_finite() && v > 0.0),
            }
        }))
    }

    pub async fn tv_episode_groups(&self, tmdb_id: i32) -> Result<Vec<TmdbEpisodeGroupSummary>> {
        if tmdb_id <= 0 {
            return Ok(Vec::new());
        }
        let path = format!("/tv/{tmdb_id}/episode_groups");
        let raw: TmdbEpisodeGroupsResponse = self
            .get_json(&path, &[], "TMDB episode groups request failed")
            .await?;

        Ok(raw
            .results
            .into_iter()
            .map(|g| TmdbEpisodeGroupSummary {
                id: g.id,
                name: g.name,
                description: non_empty_trimmed(g.description),
                group_type: g.group_type,
                group_type_label: episode_group_type_label(g.group_type).to_string(),
                episode_count: g.episode_count,
                group_count: g.group_count,
            })
            .collect())
    }

    pub async fn tv_episode_group_details(
        &self,
        group_id: &str,
    ) -> Result<TmdbEpisodeGroupDetails> {
        let trimmed = group_id.trim();
        if trimmed.is_empty()
            || !trimmed
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            bail!("Invalid episode group ID");
        }
        let path = format!("/tv/episode_group/{trimmed}");
        let params = [("language", self.preferences.language.as_str())];
        let raw: TmdbEpisodeGroupDetailRaw = self
            .get_json(&path, &params, "TMDB episode group detail request failed")
            .await?;

        let mut groups: Vec<TmdbEpisodeGroupSeason> = raw
            .groups
            .into_iter()
            .map(|mut bucket| {
                bucket.episodes.sort_by_key(|e| (e.order, e.episode_number));
                let season_num = bucket.order.max(0);
                let episodes = bucket
                    .episodes
                    .into_iter()
                    .enumerate()
                    .map(|(idx, e)| TmdbEpisodeSummary {
                        season_number: season_num,
                        episode_number: (idx as i32) + 1,
                        title: non_empty(e.name),
                        overview: non_empty(e.overview),
                        air_date: non_empty(e.air_date),
                        runtime_mins: e.runtime.filter(|&r| r > 0),
                    })
                    .collect();
                TmdbEpisodeGroupSeason {
                    order: season_num,
                    name: bucket.name,
                    episodes,
                }
            })
            .collect();
        groups.sort_by_key(|g| g.order);

        Ok(TmdbEpisodeGroupDetails {
            id: raw.id,
            name: raw.name,
            description: non_empty_trimmed(raw.description),
            group_type: raw.group_type,
            group_type_label: episode_group_type_label(raw.group_type).to_string(),
            groups,
        })
    }

    pub async fn fetch_discover_shelf(
        &self,
        shelf: &str,
        page: u32,
    ) -> Result<Vec<TmdbDiscoverEntry>> {
        let today = chrono::Utc::now().date_naive();
        let page_str = page.max(1).to_string();
        let adult_str = bool_str(self.preferences.include_adult);

        let (path, default_mt, extra_params): (&str, &str, Vec<(&str, String)>) = match shelf {
            "trending" => ("/trending/all/week", "movies", vec![]),
            "digital" => (
                "/discover/movie",
                "movies",
                vec![
                    ("with_release_type", "4".to_string()),
                    ("release_date.lte", today.format("%Y-%m-%d").to_string()),
                    (
                        "release_date.gte",
                        (today - chrono::Duration::days(90))
                            .format("%Y-%m-%d")
                            .to_string(),
                    ),
                    ("sort_by", "popularity.desc".to_string()),
                    ("vote_count.gte", "20".to_string()),
                ],
            ),
            "theaters" => (
                "/discover/movie",
                "movies",
                vec![
                    ("with_release_type", "3".to_string()),
                    ("release_date.lte", today.format("%Y-%m-%d").to_string()),
                    (
                        "release_date.gte",
                        (today - chrono::Duration::days(60))
                            .format("%Y-%m-%d")
                            .to_string(),
                    ),
                    ("sort_by", "popularity.desc".to_string()),
                    ("vote_count.gte", "15".to_string()),
                ],
            ),
            "physical" => (
                "/discover/movie",
                "movies",
                vec![
                    ("with_release_type", "5".to_string()),
                    ("release_date.lte", today.format("%Y-%m-%d").to_string()),
                    (
                        "release_date.gte",
                        (today - chrono::Duration::days(120))
                            .format("%Y-%m-%d")
                            .to_string(),
                    ),
                    ("sort_by", "popularity.desc".to_string()),
                    ("vote_count.gte", "20".to_string()),
                ],
            ),
            "upcoming" => ("/movie/upcoming", "movies", vec![]),
            "tv" => ("/trending/tv/week", "tv", vec![]),
            _ => ("/trending/all/week", "movies", vec![]),
        };

        let mut params: Vec<(&str, &str)> = vec![
            ("language", self.preferences.language.as_str()),
            ("region", self.preferences.region.as_str()),
            ("include_adult", adult_str),
            ("page", page_str.as_str()),
        ];
        for (k, v) in &extra_params {
            params.push((*k, v.as_str()));
        }

        let data: TmdbDiscoverPaged = self
            .get_json(path, &params, &format!("TMDB discover shelf '{shelf}' failed"))
            .await?;

        Ok(data
            .results
            .into_iter()
            .filter_map(|r| map_discover_raw(r, default_mt))
            .collect())
    }

    pub async fn fetch_recommendations(
        &self,
        media_type: MediaType,
        tmdb_id: i32,
    ) -> Result<Vec<TmdbDiscoverEntry>> {
        if tmdb_id <= 0 {
            return Ok(Vec::new());
        }
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let (kind, default_mt) = match media_type {
            MediaType::Movie => ("movie", "movies"),
            MediaType::Series | MediaType::Anime => ("tv", "tv"),
        };
        let url = format!("{}/{kind}/{tmdb_id}/recommendations", self.base_url);
        let res = send_with_resilience(&self.resilience, "tmdb", || {
            self.build_get(&client, &url).query(&[
                ("language", self.preferences.language.as_str()),
                ("page", "1"),
            ])
        })
        .await
        .with_context(|| format!("TMDB recommendations for {kind}/{tmdb_id} failed"))?;

        if res.status() == StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        if !res.status().is_success() {
            bail!(
                "TMDB {kind}/{tmdb_id}/recommendations returned HTTP {}",
                res.status()
            );
        }

        let data: TmdbDiscoverPaged = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .context("Invalid TMDB recommendations JSON")?;

        Ok(data
            .results
            .into_iter()
            .filter_map(|r| map_discover_raw(r, default_mt))
            .collect())
    }
}

#[async_trait]
impl MetadataProvider for TmdbClient {
    async fn search(
        &self,
        query: &str,
        media_type: Option<MediaType>,
    ) -> Result<Vec<MetadataSearchResult>> {
        match media_type {
            Some(MediaType::Movie) => {
                let items = self.search_movie(query, None).await?;
                Ok(items
                    .into_iter()
                    .map(|r| MetadataSearchResult {
                        external_id: r.tmdb_id.to_string(),
                        media_type: MediaType::Movie,
                        title: r.title,
                        year: r.year,
                        overview: r.overview,
                        poster_url: r.poster_url,
                    })
                    .collect())
            }
            Some(mt @ (MediaType::Series | MediaType::Anime)) => {
                let items = self.search_tv(query, None).await?;
                Ok(items
                    .into_iter()
                    .map(|r| MetadataSearchResult {
                        external_id: r.tmdb_id.to_string(),
                        media_type: mt,
                        title: r.title,
                        year: r.year,
                        overview: r.overview,
                        poster_url: r.poster_url,
                    })
                    .collect())
            }
            None => {
                let items = self.search_multi(query).await?;
                Ok(items
                    .into_iter()
                    .map(|r| MetadataSearchResult {
                        external_id: r.tmdb_id.to_string(),
                        media_type: if r.media_type == "movies" {
                            MediaType::Movie
                        } else {
                            MediaType::Series
                        },
                        title: r.title,
                        year: r.year,
                        overview: r.overview,
                        poster_url: r.poster_url,
                    })
                    .collect())
            }
        }
    }
}

fn map_discover_raw(raw: TmdbDiscoverRaw, default_media_type: &str) -> Option<TmdbDiscoverEntry> {
    let mt = match raw.media_type.as_deref() {
        Some("movie") => "movies",
        Some("tv") => "tv",
        Some("person") => return None,
        _ => default_media_type,
    };
    let title = non_empty_trimmed(raw.title).or_else(|| non_empty_trimmed(raw.name))?;
    let release_date =
        non_empty_trimmed(raw.release_date).or_else(|| non_empty_trimmed(raw.first_air_date));
    let year = parse_year(release_date.as_deref());
    Some(TmdbDiscoverEntry {
        tmdb_id: raw.id,
        media_type: mt.to_string(),
        title,
        year,
        release_date,
        overview: non_empty_trimmed(raw.overview),
        poster_url: image_url(TMDB_IMAGE_BASE, raw.poster_path),
        backdrop_url: image_url(TMDB_BACKDROP_BASE, raw.backdrop_path),
        vote_average: raw.vote_average.filter(|&v| v.is_finite() && v > 0.0),
        popularity: if raw.popularity.is_finite() {
            raw.popularity
        } else {
            0.0
        },
    })
}

fn bool_str(b: bool) -> &'static str {
    if b { "true" } else { "false" }
}

fn non_empty(val: Option<String>) -> Option<String> {
    val.filter(|s| !s.is_empty())
}

fn non_empty_trimmed(val: Option<String>) -> Option<String> {
    val.map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn image_url(base: &str, path: Option<String>) -> Option<String> {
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

fn parse_year(date: Option<&str>) -> Option<i32> {
    date.and_then(|d| d.get(0..4)).and_then(|y| y.parse().ok())
}

fn normalize_status(raw: Option<&str>) -> String {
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
}
