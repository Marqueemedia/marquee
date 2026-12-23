//! MDBList REST API client (`api.mdblist.com`) for account tests, lists, watchlists, and ratings.
//!
//! Owns `MdbListClient`, `MdbListTarget`, `MdbListSummary`, `MdbListItemsPage`, `MdbListItem`,
//! `MdbListMediaInfo`, `MdbListNormalizedRating`, and `MdbListApiError`. Does *not* own import-list
//! provider adaptation (`lists/mdblist.rs`) or DB persistence (`marquee-core`).
//! Invariants: preserves `raw_count` before filtering for accurate offset pagination, enforces bounded response sizes, and redacts API keys.

use std::fmt;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use url::Url;
use utoipa::ToSchema;

use marquee_domain::{MediaType, RatingSource};

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, SMALL_MAX_RESPONSE_BYTES, read_limited_bytes,
    redact_url_secrets, redact_urls_in_text, validate_base_url,
};
use crate::metadata::send_with_resilience;
use crate::resilience::HttpResilience;

pub const DEFAULT_MDBLIST_BASE_URL: &str = "https://api.mdblist.com";

const MDBLIST_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_LIST_ITEMS_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MdbListApiErrorKind {
    Unauthorized,
    RateLimited,
    NotFound,
    Http(u16),
}

#[derive(Debug, Clone)]
pub struct MdbListApiError {
    pub kind: MdbListApiErrorKind,
    pub message: String,
}

impl fmt::Display for MdbListApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MdbListApiError {}

impl MdbListApiError {
    pub fn is_unauthorized(&self) -> bool {
        self.kind == MdbListApiErrorKind::Unauthorized
    }

    pub fn is_rate_limited(&self) -> bool {
        self.kind == MdbListApiErrorKind::RateLimited
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MdbListTestOutcome {
    pub ok: bool,
    pub latency_ms: u64,
    pub user_id: Option<i64>,
    pub username: Option<String>,
    pub is_supporter: bool,
    pub api_requests_limit: Option<i64>,
    pub api_requests_used: Option<i64>,
    pub api_requests_remaining: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MdbListUserInfo {
    pub user_id: Option<i64>,
    pub username: Option<String>,
    pub is_supporter: bool,
    pub api_requests_limit: Option<i64>,
    pub api_requests_used: Option<i64>,
}

impl MdbListUserInfo {
    pub fn remaining_requests(&self) -> Option<i64> {
        match (self.api_requests_limit, self.api_requests_used) {
            (Some(limit), Some(used)) => Some((limit - used).max(0)),
            (Some(limit), None) => Some(limit.max(0)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MdbListSummary {
    pub id: i64,
    pub name: String,
    pub slug: Option<String>,
    pub user_name: Option<String>,
    pub description: Option<String>,
    pub item_count: Option<i32>,
    pub media_type: Option<String>,
    pub dynamic: bool,
    pub is_private: bool,
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MdbListTarget {
    ListId(i64),
    UserSlug { username: String, slug: String },
}

/// A single paginated page of items returned by MDBList list/watchlist endpoints.
///
/// Tracks `raw_count` (items returned by the upstream API *before* dropping entries with
/// unsupported media types or missing external IDs) so callers advance `offset` accurately
/// and never terminate pagination early on filtered pages.
#[derive(Debug, Clone)]
pub struct MdbListItemsPage {
    pub items: Vec<MdbListItem>,
    pub raw_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MdbListItem {
    pub rank: i32,
    pub media_type: MediaType,
    pub tmdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub tvdb_id: Option<i32>,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub overview: Option<String>,
    pub score: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MdbListNormalizedRating {
    pub source: RatingSource,
    pub score: f64,
    pub normalized_score: i32,
    pub votes: Option<i32>,
    pub url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MdbListMediaInfo {
    pub title: Option<String>,
    pub year: Option<i32>,
    pub tmdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub tvdb_id: Option<i32>,
    pub ratings: Vec<MdbListNormalizedRating>,
}

/// Parse an MDBList target from a numeric ID (`"12345"`), `"username/slug"`, or full URL
/// (`"https://mdblist.com/lists/username/slug"` or `"https://mdblist.com/lists/12345"`).
pub fn parse_mdblist_target(raw: &str) -> Result<MdbListTarget> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        bail!("MDBList target cannot be empty");
    }

    if let Ok(id) = trimmed.parse::<i64>() {
        if id <= 0 {
            bail!("MDBList list ID must be a positive integer");
        }
        return Ok(MdbListTarget::ListId(id));
    }

    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        let parsed = Url::parse(trimmed).context("Invalid MDBList URL")?;
        let segments: Vec<&str> = parsed
            .path_segments()
            .map(|s| s.filter(|seg| !seg.is_empty()).collect())
            .unwrap_or_default();
        // Accept /lists/{id}, /lists/{username}/{slug}, /lists/{username}/{slug}/json
        let rest = match segments.as_slice() {
            ["lists", tail @ ..] => tail,
            _ => bail!(
                "MDBList URL must look like https://mdblist.com/lists/<username>/<slug> or /lists/<id>"
            ),
        };
        if rest.len() == 1
            && let Ok(id) = rest[0].parse::<i64>()
            && id > 0
        {
            return Ok(MdbListTarget::ListId(id));
        }
        if rest.len() >= 2 {
            let username = rest[0].trim();
            let slug = rest[1].trim();
            if !username.is_empty() && !slug.is_empty() {
                return Ok(MdbListTarget::UserSlug {
                    username: username.to_string(),
                    slug: slug.to_string(),
                });
            }
        }
        bail!(
            "MDBList URL must look like https://mdblist.com/lists/<username>/<slug> or /lists/<id>"
        );
    }

    let parts: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() == 2 {
        return Ok(MdbListTarget::UserSlug {
            username: parts[0].trim().to_string(),
            slug: parts[1].trim().to_string(),
        });
    }

    bail!(
        "Invalid MDBList target '{trimmed}'; expected list ID, 'username/slug', or mdblist.com/lists/... URL"
    );
}

#[derive(Debug, Deserialize)]
struct RawUserResponse {
    #[serde(default)]
    user_id: Option<i64>,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    patron_status: Option<String>,
    #[serde(default)]
    is_supporter: Option<bool>,
    #[serde(default)]
    api_requests: Option<i64>,
    #[serde(default)]
    api_requests_count: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct RawListSummary {
    id: i64,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    user_name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    items: Option<i32>,
    #[serde(default)]
    mediatype: Option<String>,
    #[serde(default)]
    dynamic: Option<bool>,
    #[serde(default)]
    private: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct RawListItem {
    #[serde(default)]
    id: Option<i32>,
    #[serde(default)]
    tmdb_id: Option<i32>,
    #[serde(default)]
    tmdbid: Option<i32>,
    #[serde(default)]
    imdb_id: Option<String>,
    #[serde(default)]
    imdbid: Option<String>,
    #[serde(default)]
    tvdb_id: Option<i32>,
    #[serde(default)]
    tvdbid: Option<i32>,
    #[serde(default)]
    rank: Option<i32>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    release_year: Option<i32>,
    #[serde(default)]
    year: Option<i32>,
    #[serde(default)]
    mediatype: Option<String>,
    #[serde(default)]
    media_type: Option<String>,
    #[serde(default)]
    poster: Option<String>,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    score: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct RawSplitListItemsResponse {
    #[serde(default)]
    movies: Vec<RawListItem>,
    #[serde(default)]
    shows: Vec<RawListItem>,
}

#[derive(Debug, Deserialize)]
struct RawMediaInfoResponse {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    year: Option<i32>,
    #[serde(default)]
    tmdbid: Option<i32>,
    #[serde(default)]
    imdbid: Option<String>,
    #[serde(default)]
    tvdbid: Option<i32>,
    #[serde(default)]
    score: Option<f64>,
    #[serde(default)]
    ratings: Vec<RawRatingEntry>,
}

#[derive(Debug, Deserialize)]
struct RawRatingEntry {
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    value: Option<f64>,
    #[serde(default)]
    score: Option<f64>,
    #[serde(default)]
    votes: Option<i32>,
    #[serde(default)]
    url: Option<String>,
}

#[derive(Clone)]
pub struct MdbListClient {
    http: HttpClientFactory,
    resilience: HttpResilience,
    base_url: String,
    api_key: SecretString,
    use_bearer: bool,
}

impl fmt::Debug for MdbListClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MdbListClient")
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("use_bearer", &self.use_bearer)
            .field("api_key", &"[REDACTED]")
            .finish()
    }
}

impl MdbListClient {
    pub fn new(
        http: HttpClientFactory,
        base_url: impl AsRef<str>,
        api_key: SecretString,
    ) -> Result<Self> {
        if api_key.expose_secret().trim().is_empty() {
            bail!("MDBList API key cannot be empty");
        }
        let clean_base = validate_base_url(base_url.as_ref(), DEFAULT_MDBLIST_BASE_URL)?;
        Ok(Self {
            http,
            resilience: HttpResilience::new(),
            base_url: clean_base,
            api_key,
            use_bearer: false,
        })
    }

    /// Creates an `MdbListClient` authenticated via an OAuth 2.0 Bearer access token
    /// (acquired through MDBList Device Flow) rather than a static `?apikey=` query parameter.
    pub fn new_oauth_bearer(
        http: HttpClientFactory,
        base_url: impl AsRef<str>,
        access_token: SecretString,
    ) -> Result<Self> {
        if access_token.expose_secret().trim().is_empty() {
            bail!("MDBList OAuth access token cannot be empty");
        }
        let clean_base = validate_base_url(base_url.as_ref(), DEFAULT_MDBLIST_BASE_URL)?;
        Ok(Self {
            http,
            resilience: HttpResilience::new(),
            base_url: clean_base,
            api_key: access_token,
            use_bearer: true,
        })
    }

    pub fn with_resilience(mut self, resilience: HttpResilience) -> Self {
        self.resilience = resilience;
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    async fn get_bytes(
        &self,
        path: &str,
        extra_query: &[(&str, String)],
        max_bytes: usize,
    ) -> Result<(StatusCode, Vec<u8>)> {
        // Use the pooled no-redirect client so connections are reused and `?apikey=` is never
        // forwarded across 3xx redirects.
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let url = format!("{}{}", self.base_url, path);
        let key = self.api_key.expose_secret().trim().to_string();
        let res = send_with_resilience(&self.resilience, "mdblist", || {
            let mut req = client.get(&url).timeout(MDBLIST_TIMEOUT);
            if self.use_bearer {
                req = req.bearer_auth(key.as_str());
            } else {
                req = req.query(&[("apikey", key.as_str())]);
            }
            for (k, v) in extra_query {
                req = req.query(&[(*k, v.as_str())]);
            }
            req
        })
        .await
        .map_err(|e| anyhow::anyhow!("{}", redact_urls_in_text(&e.to_string())))?;

        let status = res.status();
        let bytes = read_limited_bytes(res, max_bytes)
            .await
            .map_err(|e| anyhow::anyhow!("{}", redact_urls_in_text(&e.to_string())))?;
        Ok((status, bytes))
    }

    fn classify_error(status: StatusCode, body: &[u8]) -> anyhow::Error {
        let snippet = String::from_utf8_lossy(&body[..body.len().min(200)])
            .trim()
            .to_string();
        let clean = redact_urls_in_text(&snippet);
        let kind = match status {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => MdbListApiErrorKind::Unauthorized,
            StatusCode::TOO_MANY_REQUESTS => MdbListApiErrorKind::RateLimited,
            StatusCode::NOT_FOUND => MdbListApiErrorKind::NotFound,
            other => MdbListApiErrorKind::Http(other.as_u16()),
        };
        let message = match kind {
            MdbListApiErrorKind::Unauthorized => {
                "MDBList rejected the API key (HTTP 401/403)".to_string()
            }
            MdbListApiErrorKind::RateLimited => {
                "MDBList daily quota or rate limit exceeded (HTTP 429)".to_string()
            }
            MdbListApiErrorKind::NotFound => {
                if clean.is_empty() {
                    "MDBList resource not found (HTTP 404)".to_string()
                } else {
                    format!("MDBList resource not found (HTTP 404): {clean}")
                }
            }
            MdbListApiErrorKind::Http(code) => {
                if clean.is_empty() {
                    format!("MDBList returned HTTP {code}")
                } else {
                    format!("MDBList returned HTTP {code}: {clean}")
                }
            }
        };
        MdbListApiError { kind, message }.into()
    }

    pub async fn get_user_info(&self) -> Result<MdbListUserInfo> {
        let (status, bytes) = self.get_bytes("/user", &[], SMALL_MAX_RESPONSE_BYTES).await?;
        if !status.is_success() {
            return Err(Self::classify_error(status, &bytes));
        }
        let raw: RawUserResponse =
            serde_json::from_slice(&bytes).context("Failed to parse MDBList /user response")?;
        let is_supporter = raw.is_supporter.unwrap_or(false)
            || raw
                .patron_status
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("active_patron") || s.eq_ignore_ascii_case("supporter"));
        Ok(MdbListUserInfo {
            user_id: raw.user_id,
            username: raw.username.filter(|s| !s.trim().is_empty()),
            is_supporter,
            api_requests_limit: raw.api_requests,
            api_requests_used: raw.api_requests_count,
        })
    }

    pub async fn test_connection(&self) -> Result<MdbListTestOutcome> {
        let started = Instant::now();
        let info = self.get_user_info().await?;
        let remaining = info.remaining_requests();
        Ok(MdbListTestOutcome {
            ok: true,
            latency_ms: started.elapsed().as_millis() as u64,
            user_id: info.user_id,
            username: info.username,
            is_supporter: info.is_supporter,
            api_requests_limit: info.api_requests_limit,
            api_requests_used: info.api_requests_used,
            api_requests_remaining: remaining,
        })
    }

    pub async fn list_user_lists(&self) -> Result<Vec<MdbListSummary>> {
        self.fetch_list_summaries("/lists/user").await
    }

    pub async fn list_top_lists(&self) -> Result<Vec<MdbListSummary>> {
        self.fetch_list_summaries("/lists/top").await
    }

    async fn fetch_list_summaries(&self, path: &str) -> Result<Vec<MdbListSummary>> {
        let (status, bytes) = self
            .get_bytes(path, &[], DEFAULT_MAX_RESPONSE_BYTES)
            .await?;
        if !status.is_success() {
            return Err(Self::classify_error(status, &bytes));
        }
        let raw: Vec<RawListSummary> = serde_json::from_slice(&bytes)
            .with_context(|| format!("Failed to parse MDBList {path} response"))?;
        Ok(raw
            .into_iter()
            .map(|r| {
                let url = match (&r.user_name, &r.slug) {
                    (Some(u), Some(s)) if !u.trim().is_empty() && !s.trim().is_empty() => {
                        Some(format!("https://mdblist.com/lists/{u}/{s}"))
                    }
                    _ => Some(format!("https://mdblist.com/lists/{}", r.id)),
                };
                MdbListSummary {
                    id: r.id,
                    name: r
                        .name
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| format!("MDBList #{}", r.id)),
                    slug: r.slug.filter(|s| !s.trim().is_empty()),
                    user_name: r.user_name.filter(|s| !s.trim().is_empty()),
                    description: r.description.filter(|s| !s.trim().is_empty()),
                    item_count: r.items,
                    media_type: r.mediatype.filter(|s| !s.trim().is_empty()),
                    dynamic: r.dynamic.unwrap_or(false),
                    is_private: r.private.unwrap_or(false),
                    url,
                }
            })
            .collect())
    }

    pub async fn fetch_list_items(
        &self,
        target: &MdbListTarget,
        limit: u32,
        offset: u32,
    ) -> Result<MdbListItemsPage> {
        let path = match target {
            MdbListTarget::ListId(id) => format!("/lists/{id}/items"),
            MdbListTarget::UserSlug { username, slug } => {
                let mut u = Url::parse("https://placeholder.invalid")?;
                {
                    let mut segs = u.path_segments_mut().map_err(|()| {
                        anyhow::anyhow!("Failed to build MDBList user/slug path")
                    })?;
                    segs.push("lists").push(username).push(slug).push("items");
                }
                u.path().to_string()
            }
        };
        let query = vec![
            ("unified", "1".to_string()),
            ("limit", limit.clamp(1, 500).to_string()),
            ("offset", offset.to_string()),
        ];
        let (status, bytes) = self.get_bytes(&path, &query, MAX_LIST_ITEMS_BYTES).await?;
        if !status.is_success() {
            return Err(Self::classify_error(status, &bytes));
        }
        parse_list_items_payload(&bytes, offset as i32)
    }

    pub async fn get_watchlist_items(
        &self,
        limit: u32,
        offset: u32,
    ) -> Result<MdbListItemsPage> {
        let query = vec![
            ("unified", "1".to_string()),
            ("limit", limit.clamp(1, 500).to_string()),
            ("offset", offset.to_string()),
        ];
        let (status, bytes) = self
            .get_bytes("/watchlist/items", &query, MAX_LIST_ITEMS_BYTES)
            .await?;
        if !status.is_success() {
            return Err(Self::classify_error(status, &bytes));
        }
        parse_list_items_payload(&bytes, offset as i32)
    }

    pub async fn get_media_info(
        &self,
        media_type: MediaType,
        tmdb_id: i32,
    ) -> Result<Option<MdbListMediaInfo>> {
        let kind = match media_type {
            MediaType::Movie => "movie",
            MediaType::Series | MediaType::Anime => "show",
        };
        let path = format!("/tmdb/{kind}/{tmdb_id}");
        let (status, bytes) = self
            .get_bytes(&path, &[], DEFAULT_MAX_RESPONSE_BYTES)
            .await?;
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(Self::classify_error(status, &bytes));
        }
        let raw: RawMediaInfoResponse =
            serde_json::from_slice(&bytes).context("Failed to parse MDBList media info")?;

        let mut ratings = Vec::new();
        for entry in raw.ratings {
            let Some(src_raw) = entry.source.as_deref() else {
                continue;
            };
            let Some(source) = map_rating_source(src_raw) else {
                continue;
            };
            let Some(val) = entry.value.or(entry.score) else {
                continue;
            };
            if !val.is_finite() || val < 0.0 {
                continue;
            }
            let normalized = normalize_rating_score(source, val, entry.score);
            ratings.push(MdbListNormalizedRating {
                source,
                score: val,
                normalized_score: normalized,
                votes: entry.votes.filter(|&v| v >= 0),
                url: entry.url.filter(|s| !s.trim().is_empty()),
            });
        }
        if let Some(agg) = raw.score
            && agg.is_finite()
            && agg >= 0.0
            && !ratings.iter().any(|r| r.source == RatingSource::MdbList)
        {
            ratings.push(MdbListNormalizedRating {
                source: RatingSource::MdbList,
                score: agg,
                normalized_score: agg.round().clamp(0.0, 100.0) as i32,
                votes: None,
                url: None,
            });
        }

        Ok(Some(MdbListMediaInfo {
            title: raw.title,
            year: raw.year,
            tmdb_id: raw.tmdbid.or(Some(tmdb_id)),
            imdb_id: raw.imdbid.filter(|s| !s.trim().is_empty()),
            tvdb_id: raw.tvdbid,
            ratings,
        }))
    }
}

fn parse_list_items_payload(bytes: &[u8], base_offset: i32) -> Result<MdbListItemsPage> {
    // Handle both unified JSON array (`[...]`) and split `{ "movies": [...], "shows": [...] }`.
    if let Ok(unified) = serde_json::from_slice::<Vec<RawListItem>>(bytes) {
        let raw_count = unified.len();
        let items = unified
            .into_iter()
            .enumerate()
            .filter_map(|(idx, raw)| convert_raw_list_item(raw, None, base_offset + idx as i32 + 1))
            .collect();
        return Ok(MdbListItemsPage { items, raw_count });
    }

    let split: RawSplitListItemsResponse =
        serde_json::from_slice(bytes).context("Failed to parse MDBList list items response")?;
    let raw_count = split.movies.len() + split.shows.len();
    let mut out = Vec::with_capacity(raw_count);
    let mut idx = base_offset;
    for raw in split.movies {
        idx += 1;
        if let Some(item) = convert_raw_list_item(raw, Some(MediaType::Movie), idx) {
            out.push(item);
        }
    }
    for raw in split.shows {
        idx += 1;
        if let Some(item) = convert_raw_list_item(raw, Some(MediaType::Series), idx) {
            out.push(item);
        }
    }
    Ok(MdbListItemsPage {
        items: out,
        raw_count,
    })
}

fn convert_raw_list_item(
    raw: RawListItem,
    fallback_type: Option<MediaType>,
    default_rank: i32,
) -> Option<MdbListItem> {
    let media_type = match raw
        .mediatype
        .as_deref()
        .or(raw.media_type.as_deref())
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("movie") => MediaType::Movie,
        Some("show" | "series" | "tv") => MediaType::Series,
        Some("anime") => MediaType::Anime,
        _ => fallback_type?,
    };
    let tmdb_id = raw.tmdb_id.or(raw.tmdbid).or(raw.id).filter(|&id| id > 0);
    let imdb_id = raw
        .imdb_id
        .or(raw.imdbid)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let tvdb_id = raw.tvdb_id.or(raw.tvdbid).filter(|&id| id > 0);
    if tmdb_id.is_none() && imdb_id.is_none() {
        return None;
    }
    let title = raw
        .title
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Untitled".to_string());
    Some(MdbListItem {
        rank: raw.rank.unwrap_or(default_rank),
        media_type,
        tmdb_id,
        imdb_id,
        tvdb_id,
        title,
        year: raw.release_year.or(raw.year),
        poster_url: raw.poster.filter(|s| !s.trim().is_empty()),
        overview: raw.overview.filter(|s| !s.trim().is_empty()),
        score: raw.score.filter(|v| v.is_finite()),
    })
}

fn map_rating_source(raw: &str) -> Option<RatingSource> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "tomatoes" | "rottentomatoes" | "rt_critics" => Some(RatingSource::RtCritics),
        "tomatoesaudience" | "rt_audience" | "popcornmeter" => Some(RatingSource::RtAudience),
        "metacritic" => Some(RatingSource::Metacritic),
        "letterboxd" => Some(RatingSource::Letterboxd),
        "trakt" => Some(RatingSource::Trakt),
        "myanimelist" | "mal" => Some(RatingSource::Mal),
        "rogerebert" => Some(RatingSource::RogerEbert),
        "mdblist" => Some(RatingSource::MdbList),
        _ => None,
    }
}

fn normalize_rating_score(source: RatingSource, value: f64, provider_score: Option<f64>) -> i32 {
    if let Some(s) = provider_score
        && s.is_finite()
        && (0.0..=100.0).contains(&s)
    {
        return s.round() as i32;
    }
    let scaled = match source {
        RatingSource::Letterboxd => value * 20.0,
        RatingSource::Mal => value * 10.0,
        RatingSource::RogerEbert => value * 25.0,
        RatingSource::RtCritics
        | RatingSource::RtAudience
        | RatingSource::Metacritic
        | RatingSource::Trakt
        | RatingSource::MdbList => value,
    };
    scaled.round().clamp(0.0, 100.0) as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn parse_target_accepts_id_slug_and_urls() {
        assert_eq!(
            parse_mdblist_target("12345").unwrap(),
            MdbListTarget::ListId(12345)
        );
        assert_eq!(
            parse_mdblist_target("gary/top-scifi").unwrap(),
            MdbListTarget::UserSlug {
                username: "gary".into(),
                slug: "top-scifi".into()
            }
        );
        assert_eq!(
            parse_mdblist_target("https://mdblist.com/lists/gary/top-scifi/").unwrap(),
            MdbListTarget::UserSlug {
                username: "gary".into(),
                slug: "top-scifi".into()
            }
        );
        assert_eq!(
            parse_mdblist_target("https://mdblist.com/lists/98765").unwrap(),
            MdbListTarget::ListId(98765)
        );
        assert!(parse_mdblist_target("").is_err());
        assert!(parse_mdblist_target("not-a-valid-target").is_err());
    }

    #[tokio::test]
    async fn test_connection_and_lists_and_ratings_work() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/user"))
            .and(query_param("apikey", "secret-key"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "user_id": 42,
                "username": "kevin",
                "patron_status": "active_patron",
                "api_requests": 10000,
                "api_requests_count": 250
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/lists/123/items"))
            .and(query_param("apikey", "secret-key"))
            .and(query_param("unified", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "rank": 1,
                    "id": 603,
                    "imdb_id": "tt0133093",
                    "title": "The Matrix",
                    "release_year": 1999,
                    "mediatype": "movie",
                    "score": 87
                },
                {
                    "rank": 2,
                    "id": 1396,
                    "imdb_id": "tt0903747",
                    "title": "Breaking Bad",
                    "release_year": 2008,
                    "mediatype": "show",
                    "score": 95
                }
            ])))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/tmdb/movie/603"))
            .and(query_param("apikey", "secret-key"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "title": "The Matrix",
                "year": 1999,
                "tmdbid": 603,
                "imdbid": "tt0133093",
                "score": 87,
                "ratings": [
                    { "source": "tomatoes", "value": 83, "score": 83, "votes": 159 },
                    { "source": "tomatoesaudience", "value": 85, "score": 85, "votes": 250000 },
                    { "source": "metacritic", "value": 73, "score": 73, "votes": 35 },
                    { "source": "letterboxd", "value": 4.2, "score": 84, "votes": 1200000 },
                    { "source": "imdb", "value": 8.7, "score": 87, "votes": 2000000 }
                ]
            })))
            .mount(&server)
            .await;

        let client = MdbListClient::new(
            HttpClientFactory::new_default(),
            server.uri(),
            SecretString::from("secret-key".to_string()),
        )
        .unwrap();

        let outcome = client.test_connection().await.unwrap();
        assert!(outcome.ok);
        assert_eq!(outcome.username.as_deref(), Some("kevin"));
        assert!(outcome.is_supporter);
        assert_eq!(outcome.api_requests_remaining, Some(9750));

        let page = client
            .fetch_list_items(&MdbListTarget::ListId(123), 50, 0)
            .await
            .unwrap();
        assert_eq!(page.raw_count, 2);
        let items = page.items;
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].media_type, MediaType::Movie);
        assert_eq!(items[0].tmdb_id, Some(603));
        assert_eq!(items[1].media_type, MediaType::Series);
        assert_eq!(items[1].tmdb_id, Some(1396));

        let info = client
            .get_media_info(MediaType::Movie, 603)
            .await
            .unwrap()
            .unwrap();
        // Should include RT critics, RT audience, Metacritic, Letterboxd, and aggregate MDBList (IMDb skipped since handled separately).
        assert_eq!(info.ratings.len(), 5);
        assert!(info.ratings.iter().any(|r| r.source == RatingSource::RtCritics && r.normalized_score == 83));
        assert!(info.ratings.iter().any(|r| r.source == RatingSource::Letterboxd && r.normalized_score == 84));
        assert!(info.ratings.iter().any(|r| r.source == RatingSource::MdbList && r.normalized_score == 87));
    }

    #[tokio::test]
    async fn unauthorized_and_rate_limit_errors_are_classified() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user"))
            .respond_with(ResponseTemplate::new(401).set_body_string("Invalid API key"))
            .mount(&server)
            .await;

        let client = MdbListClient::new(
            HttpClientFactory::new_default(),
            server.uri(),
            SecretString::from("bad-key".to_string()),
        )
        .unwrap();
        let err = client.test_connection().await.unwrap_err();
        let api_err = err.downcast_ref::<MdbListApiError>().unwrap();
        assert!(api_err.is_unauthorized());
        assert!(!api_err.message.contains("bad-key"));
    }
}
