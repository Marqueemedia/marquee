//! TMDB API v4 user-authenticated client (`api.themoviedb.org/4`) for private lists & watchlists.
//!
//! Owns [`TmdbV4UserClient`] and [`TmdbV4ListSummary`] for user-scoped TMDB v4 endpoints:
//! - `GET /4/account/{account_id}/{movie|tv}/{watchlist|favorites|rated}`
//! - `GET /4/account/{account_id}/lists`
//! - `GET /4/list/{list_id}`
//!
//! Does *not* own public TMDB v3 metadata/discover endpoints (`tmdb::discover`, `tmdb::movies`,
//! `tmdb::tv`) or OAuth token exchange (`lists::relay_oauth`).
//! Invariants: calls `api.themoviedb.org/4` directly using the user's encrypted v4 Bearer token
//! (never proxying private user data through the public relay), disables redirects, bounds JSON.

use std::fmt;

use anyhow::{Context, Result, bail};
use marquee_domain::MediaType;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, read_limited_json, redact_url_secrets,
    validate_base_url,
};
use crate::metadata::send_with_resilience;
use crate::resilience::HttpResilience;

use super::dto::{TmdbDiscoverEntry, TmdbDiscoverPage, TmdbDiscoverPaged, TmdbDiscoverRaw};
use super::{TMDB_BACKDROP_BASE, TMDB_IMAGE_BASE, TMDB_TIMEOUT, image_url, non_empty, non_empty_trimmed, parse_year};

pub const DEFAULT_TMDB_V4_BASE_URL: &str = "https://api.themoviedb.org/4";

/// Summary of a user's TMDB v4 list returned by `GET /4/account/{account_id}/lists`.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TmdbV4ListSummary {
    pub id: i64,
    pub name: String,
    pub description: Option<String>,
    pub number_of_items: i32,
    pub public: bool,
}

#[derive(Debug, Deserialize)]
struct RawV4ListsPage {
    #[serde(default)]
    results: Vec<RawV4ListEntry>,
}

#[derive(Debug, Deserialize)]
struct RawV4ListEntry {
    id: i64,
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    number_of_items: i32,
    #[serde(default)]
    public: i32,
}

#[derive(Debug, Deserialize)]
struct RawV4ListPage {
    #[serde(default)]
    page: Option<u32>,
    #[serde(default)]
    total_pages: Option<u32>,
    #[serde(default)]
    results: Vec<TmdbDiscoverRaw>,
}

/// User-authenticated TMDB v4 client for private watchlists, favorites, rated items, and lists.
#[derive(Clone)]
pub struct TmdbV4UserClient {
    http: HttpClientFactory,
    resilience: HttpResilience,
    base_url: String,
    access_token: SecretString,
    account_id: String,
}

impl fmt::Debug for TmdbV4UserClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TmdbV4UserClient")
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("account_id", &self.account_id)
            .field("access_token", &"[REDACTED]")
            .finish()
    }
}

impl TmdbV4UserClient {
    pub fn new(
        http: HttpClientFactory,
        base_url: &str,
        access_token: SecretString,
        account_id: impl Into<String>,
    ) -> Result<Self> {
        if access_token.expose_secret().trim().is_empty() {
            bail!("TMDB v4 user access token is required");
        }
        let account_id = account_id.into().trim().to_string();
        if account_id.is_empty()
            || account_id.len() > 128
            || !account_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            bail!("Invalid TMDB v4 account_id");
        }
        let clean_base = validate_base_url(base_url, DEFAULT_TMDB_V4_BASE_URL)?;
        Ok(Self {
            http,
            resilience: HttpResilience::new(),
            base_url: clean_base.trim_end_matches('/').to_string(),
            access_token,
            account_id,
        })
    }

    pub fn with_resilience(mut self, resilience: HttpResilience) -> Self {
        self.resilience = resilience;
        self
    }

    async fn get_json<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
        context_msg: &str,
    ) -> Result<T> {
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let url = format!("{}{}", self.base_url, path);
        let token = self.access_token.expose_secret().trim().to_string();
        let res = send_with_resilience(&self.resilience, "tmdb", || {
            let mut req = client
                .get(&url)
                .header(reqwest::header::ACCEPT, "application/json")
                .bearer_auth(&token)
                .timeout(TMDB_TIMEOUT);
            for (k, v) in query {
                req = req.query(&[(*k, v.as_str())]);
            }
            req
        })
        .await
        .with_context(|| context_msg.to_string())?;

        if !res.status().is_success() {
            bail!("TMDB v4 {} returned HTTP {}", path, res.status());
        }
        read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .with_context(|| format!("Invalid TMDB v4 JSON from {path}"))
    }

    /// Validates the user's v4 access token by fetching page 1 of their account lists.
    pub async fn test_connection(&self) -> Result<()> {
        let _ = self.list_account_lists(1).await?;
        Ok(())
    }

    /// Lists the authenticated user's TMDB v4 lists (including private lists).
    pub async fn list_account_lists(&self, page: u32) -> Result<Vec<TmdbV4ListSummary>> {
        let page_num = page.clamp(1, 50);
        let path = format!("/account/{}/lists", self.account_id);
        let raw: RawV4ListsPage = self
            .get_json(
                &path,
                &[("page", page_num.to_string())],
                "TMDB v4 account lists fetch failed",
            )
            .await?;
        Ok(raw
            .results
            .into_iter()
            .map(|r| TmdbV4ListSummary {
                id: r.id,
                name: r.name,
                description: non_empty(r.description),
                number_of_items: r.number_of_items,
                public: r.public != 0,
            })
            .collect())
    }

    /// Fetches a paginated user collection (`watchlist`, `favorites`, or `rated`) for movies or TV.
    pub async fn fetch_account_collection_page(
        &self,
        media_type: MediaType,
        collection: &str,
        page: u32,
    ) -> Result<TmdbDiscoverPage> {
        if !matches!(collection, "watchlist" | "favorites" | "rated") {
            bail!("Unsupported TMDB v4 account collection '{collection}'");
        }
        let (seg, default_mt) = match media_type {
            MediaType::Movie => ("movie", "movies"),
            MediaType::Series | MediaType::Anime => ("tv", "tv"),
        };
        let page_num = page.clamp(1, 100);
        let path = format!("/account/{}/{seg}/{collection}", self.account_id);
        let data: TmdbDiscoverPaged = self
            .get_json(
                &path,
                &[("page", page_num.to_string())],
                &format!("TMDB v4 {collection} fetch failed"),
            )
            .await?;
        let items = data
            .results
            .into_iter()
            .filter_map(|r| map_v4_discover_raw(r, default_mt))
            .collect();
        Ok(TmdbDiscoverPage {
            page: data.page.unwrap_or(page_num).max(1),
            total_pages: data.total_pages.unwrap_or(1).max(1),
            items,
        })
    }

    /// Fetches a paginated TMDB v4 list (`GET /4/list/{list_id}` — supports private lists).
    pub async fn fetch_list_page(&self, list_id: i64, page: u32) -> Result<TmdbDiscoverPage> {
        if list_id <= 0 {
            bail!("Invalid TMDB v4 list ID {list_id}");
        }
        let page_num = page.clamp(1, 100);
        let path = format!("/list/{list_id}");
        let data: RawV4ListPage = self
            .get_json(
                &path,
                &[("page", page_num.to_string())],
                &format!("TMDB v4 list {list_id} fetch failed"),
            )
            .await?;
        let items = data
            .results
            .into_iter()
            .filter_map(|r| {
                let fallback_mt = if r.title.as_deref().is_some_and(|s| !s.trim().is_empty()) {
                    "movies"
                } else {
                    "tv"
                };
                map_v4_discover_raw(r, fallback_mt)
            })
            .collect();
        Ok(TmdbDiscoverPage {
            page: data.page.unwrap_or(page_num).max(1),
            total_pages: data.total_pages.unwrap_or(1).max(1),
            items,
        })
    }
}

fn map_v4_discover_raw(r: TmdbDiscoverRaw, default_mt: &str) -> Option<TmdbDiscoverEntry> {
    let media_type = match r.media_type.as_deref() {
        Some("movie") => "movies",
        Some("tv") => "tv",
        Some(_) => return None,
        None => default_mt,
    };
    let title = match media_type {
        "movies" => non_empty_trimmed(r.title).or_else(|| non_empty_trimmed(r.name))?,
        _ => non_empty_trimmed(r.name).or_else(|| non_empty_trimmed(r.title))?,
    };
    let date = match media_type {
        "movies" => r.release_date.as_deref(),
        _ => r.first_air_date.as_deref(),
    };
    Some(TmdbDiscoverEntry {
        tmdb_id: r.id,
        media_type: media_type.to_string(),
        title,
        year: parse_year(date),
        overview: non_empty(r.overview),
        poster_url: image_url(TMDB_IMAGE_BASE, r.poster_path),
        backdrop_url: image_url(TMDB_BACKDROP_BASE, r.backdrop_path),
        vote_average: r.vote_average.filter(|&v| v.is_finite() && v > 0.0),
        popularity: if r.popularity.is_finite() {
            r.popularity
        } else {
            0.0
        },
        release_date: date.and_then(|d| {
            let t = d.trim();
            (!t.is_empty()).then(|| t.to_string())
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn tmdb_v4_client_fetches_watchlist_and_private_lists_with_bearer_token() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/account/acct123/movie/watchlist"))
            .and(header("authorization", "Bearer v4-user-secret"))
            .and(query_param("page", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "page": 1,
                "total_pages": 1,
                "results": [
                    { "id": 550, "title": "Fight Club", "release_date": "1999-10-15", "vote_average": 8.4 }
                ]
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/list/9876"))
            .and(header("authorization", "Bearer v4-user-secret"))
            .and(query_param("page", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "page": 1,
                "total_pages": 1,
                "results": [
                    { "id": 1396, "media_type": "tv", "name": "Breaking Bad", "first_air_date": "2008-01-20", "vote_average": 8.9 }
                ]
            })))
            .mount(&server)
            .await;

        let client = TmdbV4UserClient::new(
            HttpClientFactory::new_default(),
            &server.uri(),
            SecretString::from("v4-user-secret".to_string()),
            "acct123",
        )
        .expect("v4 client");
        assert!(!format!("{client:?}").contains("v4-user-secret"));

        let wl = client
            .fetch_account_collection_page(MediaType::Movie, "watchlist", 1)
            .await
            .expect("watchlist");
        assert_eq!(wl.items.len(), 1);
        assert_eq!(wl.items[0].tmdb_id, 550);

        let list = client.fetch_list_page(9876, 1).await.expect("private list");
        assert_eq!(list.items.len(), 1);
        assert_eq!(list.items[0].tmdb_id, 1396);
        assert_eq!(list.items[0].media_type, "tv");
    }
}
