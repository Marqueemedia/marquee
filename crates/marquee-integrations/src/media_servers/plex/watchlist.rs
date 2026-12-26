//! Plex Discover Watchlist API client (`discover.provider.plex.tv`) with paginated GUID parsing.
//!
//! Owns `PlexWatchlistClient`, `PlexWatchlistFetchResult`, `PlexWatchlistEntry`, `PlexWatchlistGuids`,
//! `PlexWatchlistError`, and `parse_plex_guid_strings`. Does *not* own Plex Media Server library
//! refreshes (`media_servers/plex/mod.rs`), OAuth PINs (`cloud.rs`), or sync state (`marquee-core::watchlist`).
//! Invariants: rate-limited via `HttpResilience`, SSRF-checked no-redirect HTTP, and flags `truncated` at page cap so callers skip pruning.

use chrono::{DateTime, TimeZone, Utc};
use reqwest::StatusCode;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use thiserror::Error;

use marquee_domain::MediaType;

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, read_limited_json, redact_secrets_in_text,
    validate_base_url,
};
use crate::resilience::HttpResilience;

use super::headers::apply_plex_headers;

pub const DEFAULT_PLEX_DISCOVER_BASE_URL: &str = "https://discover.provider.plex.tv";
const WATCHLIST_PAGE_SIZE: usize = 50;
const MAX_WATCHLIST_PAGES: usize = 40;
const PLEX_RATE_LIMIT_RPS: u32 = 4;
const SMALL_METADATA_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_RATING_KEY_LEN: usize = 128;

#[derive(Debug, Error)]
pub enum PlexWatchlistError {
    #[error("Plex token was rejected or expired (HTTP {0})")]
    Unauthorized(u16),
    #[error("Plex Watchlist request failed: {0}")]
    Http(String),
    #[error("Invalid Plex Watchlist response: {0}")]
    Parse(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlexWatchlistGuids {
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlexWatchlistEntry {
    pub rating_key: String,
    pub media_type: MediaType,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub watchlisted_at: Option<DateTime<Utc>>,
    pub guids: PlexWatchlistGuids,
}

#[derive(Debug, Deserialize)]
struct PlexContainerEnvelope {
    #[serde(rename = "MediaContainer")]
    media_container: Option<PlexWatchlistContainer>,
}

#[derive(Debug, Deserialize)]
struct PlexWatchlistContainer {
    #[serde(rename = "totalSize", default)]
    total_size: Option<usize>,
    #[serde(rename = "Metadata", default)]
    metadata: Vec<PlexMetadataItem>,
}

#[derive(Debug, Deserialize)]
struct PlexMetadataItem {
    #[serde(rename = "ratingKey", default)]
    rating_key: Option<String>,
    #[serde(rename = "type", default)]
    media_type: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    year: Option<i32>,
    #[serde(default)]
    thumb: Option<String>,
    #[serde(rename = "watchlistedAt", default)]
    watchlisted_at: Option<i64>,
    #[serde(rename = "Guid", default)]
    guids: Vec<PlexGuidItem>,
}

#[derive(Debug, Deserialize)]
struct PlexGuidItem {
    id: String,
}

/// Paginated result returned by [`PlexWatchlistClient::fetch_watchlist`].
///
/// When `truncated` is `true`, the client hit its pagination safety cap before exhausting the
/// upstream watchlist; callers MUST skip pruning absent items so entries beyond the cap are
/// never deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlexWatchlistFetchResult {
    pub entries: Vec<PlexWatchlistEntry>,
    pub truncated: bool,
}

/// Client for Plex Discover's Watchlist API (`discover.provider.plex.tv`) backed by
/// instance-owned `HttpClientFactory` and `HttpResilience`.
#[derive(Clone)]
pub struct PlexWatchlistClient {
    http: HttpClientFactory,
    resilience: HttpResilience,
    base_url: String,
    max_pages: usize,
}

impl PlexWatchlistClient {
    pub fn new(http: HttpClientFactory, resilience: HttpResilience) -> Self {
        Self {
            http,
            resilience,
            base_url: DEFAULT_PLEX_DISCOVER_BASE_URL.to_string(),
            max_pages: MAX_WATCHLIST_PAGES,
        }
    }

    /// Override the Plex Discover base URL (intended for tests with wiremock).
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into().trim().trim_end_matches('/').to_string();
        self
    }

    /// Overrides the maximum pagination depth (minimum 1). Useful for verifying truncation safety.
    pub fn with_max_pages(mut self, max_pages: usize) -> Self {
        self.max_pages = max_pages.max(1);
        self
    }

    /// Fetches paginated movie/show entries from the user's Plex Discover Watchlist.
    pub async fn fetch_watchlist(
        &self,
        plex_token: &SecretString,
        client_identifier: &str,
    ) -> Result<PlexWatchlistFetchResult, PlexWatchlistError> {
        let base = validate_base_url(&self.base_url, DEFAULT_PLEX_DISCOVER_BASE_URL)
            .map_err(|e| PlexWatchlistError::Http(redact_secrets_in_text(&e.to_string())))?;

        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await
            .map_err(|e| PlexWatchlistError::Http(redact_secrets_in_text(&e.to_string())))?;

        let url = format!("{base}/library/sections/watchlist/all");
        let mut entries = Vec::new();
        let mut start = 0usize;
        let mut exhausted = false;

        for _page in 0..self.max_pages {
            self.resilience
                .acquire_rate_limit("plex_discover", PLEX_RATE_LIMIT_RPS)
                .await;

            let start_str = start.to_string();
            let size_str = WATCHLIST_PAGE_SIZE.to_string();
            let res = self
                .resilience
                .send_with_retry("plex_discover", || {
                    apply_plex_headers(
                        client.get(&url).query(&[
                            ("includeCollections", "1"),
                            ("includeExternalMedia", "1"),
                            ("X-Plex-Container-Start", start_str.as_str()),
                            ("X-Plex-Container-Size", size_str.as_str()),
                        ]),
                        "application/json",
                        client_identifier,
                        Some(plex_token.expose_secret()),
                    )
                })
                .await
                .map_err(|e| PlexWatchlistError::Http(redact_secrets_in_text(&e.to_string())))?;

            let status = res.status();
            if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
                return Err(PlexWatchlistError::Unauthorized(status.as_u16()));
            }
            if !status.is_success() {
                return Err(PlexWatchlistError::Http(format!(
                    "Plex Watchlist returned HTTP {status}"
                )));
            }

            let envelope: PlexContainerEnvelope =
                read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
                    .await
                    .map_err(|e| PlexWatchlistError::Parse(e.to_string()))?;

            // Never treat a 200 payload missing `MediaContainer` as an empty/exhausted watchlist;
            // doing so would prune all previously synced `source = 'plex'` items.
            let Some(container) = envelope.media_container else {
                return Err(PlexWatchlistError::Parse(
                    "Plex Watchlist response missing MediaContainer".to_string(),
                ));
            };
            let page_count = container.metadata.len();
            let total_size = container.total_size.unwrap_or(0);

            for item in container.metadata {
                if let Some(parsed) = parse_watchlist_item(item) {
                    entries.push(parsed);
                }
            }

            if page_count == 0 {
                exhausted = true;
                break;
            }
            start = start.saturating_add(page_count);
            if total_size > 0 {
                if start >= total_size {
                    exhausted = true;
                    break;
                }
            } else if page_count < WATCHLIST_PAGE_SIZE {
                exhausted = true;
                break;
            }
        }

        Ok(PlexWatchlistFetchResult {
            entries,
            truncated: !exhausted,
        })
    }

    /// Resolves external GUIDs (`tmdb://`, `tvdb://`, `imdb://`) for a Plex Discover `ratingKey`
    /// when the watchlist listing omitted the `Guid` array.
    pub async fn fetch_metadata_guids(
        &self,
        plex_token: &SecretString,
        client_identifier: &str,
        rating_key: &str,
    ) -> Result<PlexWatchlistGuids, PlexWatchlistError> {
        let key = rating_key.trim();
        if key.is_empty()
            || key.len() > MAX_RATING_KEY_LEN
            || key
                .chars()
                .any(|c| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_')))
        {
            return Err(PlexWatchlistError::Parse(
                "Invalid Plex ratingKey".to_string(),
            ));
        }

        let base = validate_base_url(&self.base_url, DEFAULT_PLEX_DISCOVER_BASE_URL)
            .map_err(|e| PlexWatchlistError::Http(redact_secrets_in_text(&e.to_string())))?;

        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await
            .map_err(|e| PlexWatchlistError::Http(redact_secrets_in_text(&e.to_string())))?;

        self.resilience
            .acquire_rate_limit("plex_discover", PLEX_RATE_LIMIT_RPS)
            .await;

        let url = format!("{base}/library/metadata/{key}");
        let res = self
            .resilience
            .send_with_retry("plex_discover", || {
                apply_plex_headers(
                    client.get(&url),
                    "application/json",
                    client_identifier,
                    Some(plex_token.expose_secret()),
                )
            })
            .await
            .map_err(|e| PlexWatchlistError::Http(redact_secrets_in_text(&e.to_string())))?;

        let status = res.status();
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(PlexWatchlistError::Unauthorized(status.as_u16()));
        }
        if status == StatusCode::NOT_FOUND {
            return Ok(PlexWatchlistGuids {
                tmdb_id: None,
                tvdb_id: None,
                imdb_id: None,
            });
        }
        if !status.is_success() {
            return Err(PlexWatchlistError::Http(format!(
                "Plex metadata lookup returned HTTP {status}"
            )));
        }

        let envelope: PlexContainerEnvelope = read_limited_json(res, SMALL_METADATA_RESPONSE_BYTES)
            .await
            .map_err(|e| PlexWatchlistError::Parse(e.to_string()))?;

        let guids = envelope
            .media_container
            .and_then(|c| c.metadata.into_iter().next())
            .map(|m| parse_guids(&m.guids))
            .unwrap_or(PlexWatchlistGuids {
                tmdb_id: None,
                tvdb_id: None,
                imdb_id: None,
            });
        Ok(guids)
    }
}

fn parse_watchlist_item(item: PlexMetadataItem) -> Option<PlexWatchlistEntry> {
    let media_type = match item.media_type.as_deref()?.trim().to_ascii_lowercase().as_str() {
        "movie" => MediaType::Movie,
        "show" => MediaType::Series,
        _ => return None,
    };
    let rating_key = item.rating_key?.trim().to_string();
    if rating_key.is_empty() {
        return None;
    }
    let title = item.title.unwrap_or_default().trim().to_string();
    if title.is_empty() {
        return None;
    }
    let poster_url = item
        .thumb
        .as_deref()
        .map(str::trim)
        .filter(|u| {
            !u.chars().any(char::is_control)
                && (u.starts_with("https://") || u.starts_with("http://"))
        })
        .map(str::to_string);
    let watchlisted_at = item
        .watchlisted_at
        .and_then(|ts| Utc.timestamp_opt(ts, 0).single());
    let guids = parse_guids(&item.guids);

    Some(PlexWatchlistEntry {
        rating_key,
        media_type,
        title,
        year: item.year.filter(|&y| y > 1800 && y < 3000),
        poster_url,
        watchlisted_at,
        guids,
    })
}

pub fn parse_plex_guid_strings(raw_ids: &[&str]) -> PlexWatchlistGuids {
    let mut tmdb_id = None;
    let mut tvdb_id = None;
    let mut imdb_id = None;

    for raw in raw_ids {
        let trimmed = raw.trim();
        if tmdb_id.is_none()
            && let Some(rest) = trimmed
                .strip_prefix("tmdb://")
                .or_else(|| trimmed.strip_prefix("themoviedb://"))
            && let Ok(parsed) = rest.split(['?', '/']).next().unwrap_or("").parse::<i32>()
            && parsed > 0
        {
            tmdb_id = Some(parsed);
        } else if tvdb_id.is_none()
            && let Some(rest) = trimmed
                .strip_prefix("tvdb://")
                .or_else(|| trimmed.strip_prefix("thetvdb://"))
            && let Ok(parsed) = rest.split(['?', '/']).next().unwrap_or("").parse::<i32>()
            && parsed > 0
        {
            tvdb_id = Some(parsed);
        } else if imdb_id.is_none()
            && let Some(rest) = trimmed.strip_prefix("imdb://")
        {
            let candidate = rest.split(['?', '/']).next().unwrap_or("").trim();
            if candidate.starts_with("tt")
                && candidate.len() >= 3
                && candidate.len() <= 32
                && candidate[2..].bytes().all(|b| b.is_ascii_digit())
            {
                imdb_id = Some(candidate.to_string());
            }
        }
    }

    PlexWatchlistGuids {
        tmdb_id,
        tvdb_id,
        imdb_id,
    }
}

fn parse_guids(guids: &[PlexGuidItem]) -> PlexWatchlistGuids {
    let refs: Vec<&str> = guids.iter().map(|g| g.id.as_str()).collect();
    parse_plex_guid_strings(&refs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn parses_plex_guid_schemes() {
        let parsed = parse_plex_guid_strings(&[
            "imdb://tt1160419",
            "tmdb://438631",
            "tvdb://12345?lang=en",
        ]);
        assert_eq!(parsed.tmdb_id, Some(438631));
        assert_eq!(parsed.tvdb_id, Some(12345));
        assert_eq!(parsed.imdb_id.as_deref(), Some("tt1160419"));
    }

    #[tokio::test]
    async fn fetches_paginated_watchlist_resolves_guids_and_classifies_401() {
        let srv = MockServer::start().await;

        let mut page1_items = Vec::new();
        for idx in 0..WATCHLIST_PAGE_SIZE {
            page1_items.push(serde_json::json!({
                "ratingKey": format!("rk_{idx}"),
                "type": "movie",
                "title": format!("Movie {idx}"),
                "year": 2024,
                "thumb": "https://metadata-static.plex.tv/p.jpg",
                "watchlistedAt": 1_700_000_000 + idx as i64,
                "Guid": [
                    { "id": format!("tmdb://{}", 1000 + idx) },
                    { "id": format!("imdb://tt{:07}", idx + 1) }
                ]
            }));
        }

        Mock::given(method("GET"))
            .and(path("/library/sections/watchlist/all"))
            .and(query_param("X-Plex-Container-Start", "0"))
            .and(header("X-Plex-Token", "valid-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": {
                    "size": WATCHLIST_PAGE_SIZE,
                    "totalSize": WATCHLIST_PAGE_SIZE + 1,
                    "Metadata": page1_items
                }
            })))
            .mount(&srv)
            .await;

        Mock::given(method("GET"))
            .and(path("/library/sections/watchlist/all"))
            .and(query_param(
                "X-Plex-Container-Start",
                WATCHLIST_PAGE_SIZE.to_string(),
            ))
            .and(header("X-Plex-Token", "valid-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": {
                    "size": 1,
                    "totalSize": WATCHLIST_PAGE_SIZE + 1,
                    "Metadata": [
                        {
                            "ratingKey": "show_without_guids",
                            "type": "show",
                            "title": "Severance",
                            "year": 2022,
                            "watchlistedAt": 1_700_009_999
                        }
                    ]
                }
            })))
            .mount(&srv)
            .await;

        Mock::given(method("GET"))
            .and(path("/library/metadata/show_without_guids"))
            .and(header("X-Plex-Token", "valid-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": {
                    "Metadata": [{
                        "ratingKey": "show_without_guids",
                        "Guid": [
                            { "id": "tmdb://95396" },
                            { "id": "tvdb://371980" },
                            { "id": "imdb://tt11280740" }
                        ]
                    }]
                }
            })))
            .mount(&srv)
            .await;

        Mock::given(method("GET"))
            .and(path("/library/sections/watchlist/all"))
            .and(header("X-Plex-Token", "expired-token"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&srv)
            .await;

        let client = PlexWatchlistClient::new(
            HttpClientFactory::new_default(),
            HttpResilience::new(),
        )
        .with_base_url(srv.uri());

        let token = SecretString::from("valid-token".to_string());
        let fetched = client
            .fetch_watchlist(&token, "marquee-test")
            .await
            .expect("watchlist fetch should succeed");
        assert!(!fetched.truncated);
        let entries = fetched.entries;
        assert_eq!(entries.len(), WATCHLIST_PAGE_SIZE + 1);
        assert_eq!(entries[0].media_type, MediaType::Movie);
        assert_eq!(entries[0].guids.tmdb_id, Some(1000));

        // Capping max_pages to 1 on a 2-page watchlist must report `truncated = true`.
        let capped = client
            .clone()
            .with_max_pages(1)
            .fetch_watchlist(&token, "marquee-test")
            .await
            .expect("capped watchlist fetch should succeed");
        assert!(capped.truncated);
        assert_eq!(capped.entries.len(), WATCHLIST_PAGE_SIZE);

        let last = entries.last().unwrap();
        assert_eq!(last.rating_key, "show_without_guids");
        assert_eq!(last.media_type, MediaType::Series);
        assert_eq!(last.guids.tmdb_id, None);

        let resolved = client
            .fetch_metadata_guids(&token, "marquee-test", &last.rating_key)
            .await
            .expect("metadata lookup should succeed");
        assert_eq!(resolved.tmdb_id, Some(95396));
        assert_eq!(resolved.tvdb_id, Some(371980));
        assert_eq!(resolved.imdb_id.as_deref(), Some("tt11280740"));

        let expired = SecretString::from("expired-token".to_string());
        let err = client
            .fetch_watchlist(&expired, "marquee-test")
            .await
            .expect_err("401 should fail");
        assert!(matches!(err, PlexWatchlistError::Unauthorized(401)));

        // HTTP 200 JSON missing `MediaContainer` must fail with Parse (never empty/exhausted).
        let bad_srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/library/sections/watchlist/all"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .mount(&bad_srv)
            .await;
        let bad_client = PlexWatchlistClient::new(
            HttpClientFactory::new_default(),
            HttpResilience::new(),
        )
        .with_base_url(bad_srv.uri());
        let bad_err = bad_client
            .fetch_watchlist(&token, "marquee-test")
            .await
            .expect_err("missing MediaContainer must error");
        assert!(matches!(bad_err, PlexWatchlistError::Parse(_)));
    }
}
