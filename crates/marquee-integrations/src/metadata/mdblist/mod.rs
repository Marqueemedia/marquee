//! MDBList REST API client (`api.mdblist.com`) for account tests, lists, and watchlists.
//!
//! Owns `MdbListClient` transport, error classification, and list-item parsing. Does *not* own
//! DTOs/target parser (`mdblist::dto`), import-list provider adaptation (`lists/mdblist.rs`), or
//! DB persistence (`marquee-core`). Global ratings sync was retired (MDBList is lists-only).
//! Invariants: preserves `raw_count` before filtering for accurate offset pagination, enforces
//! bounded response sizes, preserves SSRF/CB error chains, and redacts API keys/Bearer tokens.

mod dto;

use std::fmt;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use secrecy::{ExposeSecret, SecretString};
use url::Url;

use marquee_domain::MediaType;

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, SMALL_MAX_RESPONSE_BYTES, SsrfBlockedError,
    read_limited_bytes, redact_secrets_in_text, redact_url_secrets, redact_urls_in_text,
    validate_base_url,
};
use crate::metadata::{send_with_resilience, strip_bearer_prefix};
use crate::resilience::{CircuitBreakerOpenError, HttpResilience};

use self::dto::{RawListItem, RawListSummary, RawSplitListItemsResponse, RawUserResponse};
pub use self::dto::{
    MdbListApiError, MdbListApiErrorKind, MdbListItem, MdbListItemsPage, MdbListSummary,
    MdbListTarget, MdbListTestOutcome, MdbListUserInfo, parse_mdblist_target,
};

pub const DEFAULT_MDBLIST_BASE_URL: &str = "https://api.mdblist.com";

const MDBLIST_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_LIST_ITEMS_BYTES: usize = 16 * 1024 * 1024;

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
        let stripped = strip_bearer_prefix(access_token.expose_secret());
        if stripped.is_empty() {
            bail!("MDBList OAuth access token cannot be empty");
        }
        let clean_base = validate_base_url(base_url.as_ref(), DEFAULT_MDBLIST_BASE_URL)?;
        Ok(Self {
            http,
            resilience: HttpResilience::new(),
            base_url: clean_base,
            api_key: SecretString::from(stripped.to_string()),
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

    fn sanitize_transport_error(err: anyhow::Error) -> anyhow::Error {
        if err.downcast_ref::<SsrfBlockedError>().is_some()
            || err.downcast_ref::<CircuitBreakerOpenError>().is_some()
        {
            return err;
        }
        anyhow::anyhow!("{}", redact_secrets_in_text(&err.to_string()))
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
        .map_err(Self::sanitize_transport_error)?;

        let status = res.status();
        let bytes = read_limited_bytes(res, max_bytes)
            .await
            .map_err(Self::sanitize_transport_error)?;
        Ok((status, bytes))
    }

    fn classify_error(status: StatusCode, body: &[u8]) -> anyhow::Error {
        let snippet = String::from_utf8_lossy(&body[..body.len().min(200)])
            .trim()
            .to_string();
        let clean = redact_urls_in_text(&redact_secrets_in_text(&snippet));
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
            || raw.patron_status.as_deref().is_some_and(|s| {
                s.eq_ignore_ascii_case("active_patron") || s.eq_ignore_ascii_case("supporter")
            });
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

    pub async fn get_watchlist_items(&self, limit: u32, offset: u32) -> Result<MdbListItemsPage> {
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
    if tmdb_id.is_none() && imdb_id.is_none() && tvdb_id.is_none() {
        return None;
    }
    let title = raw
        .title
        .map(|s| s.trim().to_string())
        .filter(|s| !s.trim().is_empty())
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

#[cfg(test)]
mod tests;
