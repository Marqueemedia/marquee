//! MyAnimeList API v2 OAuth import list provider adapter (`api.myanimelist.net/v2`).
//!
//! Owns [`MyAnimeListImportConfig`], [`MalWatchStatus`], and [`MyAnimeListImportListProvider`]
//! implementing [`ImportListProvider`]. Does *not* own OAuth refresh (`lists::relay_oauth`) or
//! local `anime_id_mappings` resolution (`marquee-core::import_lists::sync`).
//! Invariants: emits 0..100 scores, sanitizes poster URLs, stops pagination accurately on
//! `count < page_limit`, and reports `truncated` when `paging.next` remains.

use std::collections::HashSet;
use std::fmt;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use marquee_domain::{ImportListProviderType, MediaType};

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, is_ssrf_blocked_error, read_limited_bytes,
    validate_base_url,
};
use crate::metadata::send_with_resilience;
use crate::resilience::{CircuitBreakerOpenError, ClassifiedHttpError, HttpResilience};

use super::http_fetch::{sanitize_https_poster_url, scrub_secret_text};
use super::{ExternalListItem, ImportListFetchResult, ImportListProvider};

pub const DEFAULT_MAL_BASE_URL: &str = "https://api.myanimelist.net/v2";
const MAL_TIMEOUT: Duration = Duration::from_secs(20);
const MAL_PAGE_SIZE: usize = 100;
const MAL_MAX_PAGES: usize = 5;

/// Typed error returned when MyAnimeList rejects an OAuth Bearer token with HTTP 401/403.
#[derive(Debug)]
pub struct MalApiUnauthorizedError(pub u16);

impl fmt::Display for MalApiUnauthorizedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "MyAnimeList rejected the OAuth token (HTTP {}) — please reconnect MyAnimeList",
            self.0
        )
    }
}

impl std::error::Error for MalApiUnauthorizedError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum MalWatchStatus {
    #[default]
    PlanToWatch,
    Watching,
    Completed,
    OnHold,
    Dropped,
    All,
}

impl MalWatchStatus {
    fn api_param(self) -> Option<&'static str> {
        match self {
            Self::PlanToWatch => Some("plan_to_watch"),
            Self::Watching => Some("watching"),
            Self::Completed => Some("completed"),
            Self::OnHold => Some("on_hold"),
            Self::Dropped => Some("dropped"),
            Self::All => None,
        }
    }
}

/// Provider-specific configuration stored in `import_lists.config_json` for MyAnimeList.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MyAnimeListImportConfig {
    #[serde(default)]
    pub status: MalWatchStatus,
    #[serde(default = "default_mal_limit")]
    pub limit: u32,
}

fn default_mal_limit() -> u32 {
    200
}

impl Default for MyAnimeListImportConfig {
    fn default() -> Self {
        Self {
            status: MalWatchStatus::PlanToWatch,
            limit: default_mal_limit(),
        }
    }
}

impl MyAnimeListImportConfig {
    pub fn validate(&self) -> Result<()> {
        if self.limit == 0 {
            bail!("MyAnimeList import list limit must be at least 1");
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
struct RawMalListPage {
    #[serde(default)]
    data: Vec<RawMalListEntry>,
    #[serde(default)]
    paging: Option<RawMalPaging>,
}

#[derive(Debug, Deserialize)]
struct RawMalPaging {
    #[serde(default)]
    next: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawMalListEntry {
    node: RawMalNode,
}

#[derive(Debug, Deserialize)]
struct RawMalNode {
    id: i32,
    title: String,
    #[serde(default)]
    media_type: Option<String>,
    #[serde(default)]
    start_date: Option<String>,
    #[serde(default)]
    mean: Option<f64>,
    #[serde(default)]
    alternative_titles: Option<RawMalAltTitles>,
    #[serde(default)]
    main_picture: Option<RawMalPicture>,
}

#[derive(Debug, Deserialize)]
struct RawMalAltTitles {
    #[serde(default)]
    en: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawMalPicture {
    #[serde(default)]
    large: Option<String>,
    #[serde(default)]
    medium: Option<String>,
}

/// [`ImportListProvider`] fetching an authenticated user's MyAnimeList anime list.
pub struct MyAnimeListImportListProvider {
    http: HttpClientFactory,
    resilience: HttpResilience,
    config: MyAnimeListImportConfig,
    access_token: Option<SecretString>,
    base_url: String,
}

impl MyAnimeListImportListProvider {
    pub fn new(
        http: HttpClientFactory,
        resilience: HttpResilience,
        config: MyAnimeListImportConfig,
        access_token: Option<SecretString>,
    ) -> Self {
        Self {
            http,
            resilience,
            config,
            access_token,
            base_url: DEFAULT_MAL_BASE_URL.to_string(),
        }
    }

    pub fn with_base_url(mut self, base_url: Option<String>) -> Result<Self> {
        if let Some(raw) = base_url.filter(|s| !s.trim().is_empty()) {
            let valid = validate_base_url(&raw, DEFAULT_MAL_BASE_URL)
                .context("Invalid MyAnimeList base URL")?;
            self.base_url = valid.trim_end_matches('/').to_string();
        }
        Ok(self)
    }

    fn require_token(&self) -> Result<&str> {
        self.access_token
            .as_ref()
            .map(|s| s.expose_secret().trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "MyAnimeList account is not connected (click Sign in with MyAnimeList)"
                )
            })
    }

    async fn fetch_page(&self, offset: usize, page_limit: usize) -> Result<RawMalListPage> {
        let token = self.require_token()?.to_string();
        let url = format!("{}/users/@me/animelist", self.base_url);
        let limit_str = page_limit.clamp(1, MAL_PAGE_SIZE).to_string();
        let offset_str = offset.to_string();
        let status_param = self.config.status.api_param();
        let client = self.http.get_or_build_no_redirects(false, None).await?;

        let res = send_with_resilience(&self.resilience, "myanimelist", || {
            let mut req = client
                .get(&url)
                .header(reqwest::header::ACCEPT, "application/json")
                .bearer_auth(&token)
                .query(&[
                    (
                        "fields",
                        "media_type,start_date,mean,alternative_titles,main_picture",
                    ),
                    ("limit", limit_str.as_str()),
                    ("offset", offset_str.as_str()),
                ])
                .timeout(MAL_TIMEOUT);
            if let Some(st) = status_param {
                req = req.query(&[("status", st)]);
            }
            req
        })
        .await
        .map_err(|e| {
            if is_ssrf_blocked_error(e.as_ref())
                || e.downcast_ref::<CircuitBreakerOpenError>().is_some()
                || e.downcast_ref::<ClassifiedHttpError>().is_some()
            {
                e
            } else {
                anyhow::anyhow!(
                    "MyAnimeList fetch failed: {}",
                    scrub_secret_text(&e.to_string(), self.access_token.as_ref())
                )
            }
        })?;

        let status = res.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(MalApiUnauthorizedError(status.as_u16()).into());
        }
        if !status.is_success() {
            return Err(anyhow::Error::new(ClassifiedHttpError::from_status_and_headers(
                status,
                res.headers(),
                format!("MyAnimeList returned HTTP {}", status.as_u16()),
            )));
        }
        let bytes = read_limited_bytes(res, DEFAULT_MAX_RESPONSE_BYTES).await?;
        serde_json::from_slice(&bytes).context("Failed parsing MyAnimeList animelist JSON")
    }
}

#[async_trait]
impl ImportListProvider for MyAnimeListImportListProvider {
    fn provider_type(&self) -> ImportListProviderType {
        ImportListProviderType::MyAnimeList
    }

    async fn fetch_items(&self, max_items: usize) -> Result<ImportListFetchResult> {
        self.config.validate()?;
        let cap = max_items.min(self.config.limit.clamp(1, 500) as usize);
        if cap == 0 {
            return Ok(ImportListFetchResult::complete(Vec::new()));
        }

        let mut out = Vec::new();
        let mut seen = HashSet::<i32>::new();
        let mut offset = 0usize;
        let mut truncated = false;

        for page_idx in 0..MAL_MAX_PAGES {
            if out.len() >= cap {
                break;
            }
            let remaining = cap - out.len();
            let page_limit = remaining.min(MAL_PAGE_SIZE);
            let page = self.fetch_page(offset, page_limit).await?;
            let count = page.data.len();
            if count == 0 {
                break;
            }
            for entry in page.data {
                let node = entry.node;
                if node.id <= 0 || !seen.insert(node.id) {
                    continue;
                }
                if out.len() >= cap {
                    truncated = true;
                    break;
                }
                let title = node
                    .alternative_titles
                    .and_then(|a| a.en)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| node.title.trim().to_string());
                let media_type = if node
                    .media_type
                    .as_deref()
                    .is_some_and(|m| m.eq_ignore_ascii_case("movie"))
                {
                    MediaType::Movie
                } else {
                    MediaType::Anime
                };
                let year = node
                    .start_date
                    .as_deref()
                    .and_then(|d| d.get(0..4))
                    .and_then(|y| y.parse::<i32>().ok())
                    .filter(|&y| (1900..=2100).contains(&y));
                let poster_url = node
                    .main_picture
                    .and_then(|p| p.large.or(p.medium))
                    .and_then(|u| sanitize_https_poster_url(&u));
                // MAL mean is 0.0..=10.0; scale to 0..=100 for ImportList.min_rating parity.
                let score = node
                    .mean
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .map(|v| (v * 10.0).clamp(0.0, 100.0));
                out.push(ExternalListItem {
                    rank: (out.len() + 1) as i32,
                    media_type,
                    tmdb_id: None,
                    imdb_id: None,
                    tvdb_id: None,
                    anilist_id: None,
                    mal_id: Some(node.id),
                    title,
                    year,
                    poster_url,
                    overview: None,
                    score,
                });
            }
            offset += count;
            let has_next = page.paging.and_then(|p| p.next).is_some();
            if out.len() >= cap || page_idx + 1 >= MAL_MAX_PAGES {
                if has_next {
                    truncated = true;
                }
                break;
            }
            if !has_next || count < page_limit {
                break;
            }
        }
        Ok(ImportListFetchResult::new(out, truncated))
    }

    async fn test_connection(&self) -> Result<()> {
        self.config.validate()?;
        let _ = self.fetch_page(0, 1).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn myanimelist_provider_fetches_animelist_with_bearer_auth() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/@me/animelist"))
            .and(header("authorization", "Bearer mal-secret-tok"))
            .and(query_param("status", "plan_to_watch"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [
                    {
                        "node": {
                            "id": 52991,
                            "title": "Sousou no Frieren",
                            "media_type": "tv",
                            "start_date": "2023-09-29",
                            "mean": 9.31,
                            "alternative_titles": { "en": "Frieren: Beyond Journey's End" },
                            "main_picture": { "large": "https://cdn.myanimelist.net/images/frieren.jpg" }
                        }
                    },
                    {
                        "node": {
                            "id": 32281,
                            "title": "Kimi no Na wa.",
                            "media_type": "movie",
                            "start_date": "2016-08-26",
                            "mean": 8.84
                        }
                    }
                ],
                "paging": {}
            })))
            .mount(&server)
            .await;

        let provider = MyAnimeListImportListProvider::new(
            HttpClientFactory::new_default(),
            HttpResilience::new(),
            MyAnimeListImportConfig::default(),
            Some(SecretString::from("mal-secret-tok".to_string())),
        )
        .with_base_url(Some(server.uri()))
        .expect("valid base url");

        let res = provider.fetch_items(50).await.expect("fetch mal");
        let items = res.items;
        assert!(!res.truncated);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].media_type, MediaType::Anime);
        assert_eq!(items[0].mal_id, Some(52991));
        assert_eq!(items[0].title, "Frieren: Beyond Journey's End");
        assert_eq!(items[0].year, Some(2023));
        assert!((items[0].score.unwrap() - 93.1).abs() < 0.01);
        assert_eq!(items[1].media_type, MediaType::Movie);
        assert_eq!(items[1].mal_id, Some(32281));
    }

    #[tokio::test]
    async fn mal_flags_truncated_when_paging_next_exists_and_fails_closed_on_bad_base_url() {
        assert!(
            MyAnimeListImportListProvider::new(
                HttpClientFactory::new_default(),
                HttpResilience::new(),
                MyAnimeListImportConfig::default(),
                Some(SecretString::from("tok".to_string())),
            )
            .with_base_url(Some("http://169.254.169.254/v2".to_string()))
            .is_err()
        );

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/@me/animelist"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{ "node": { "id": 1, "title": "One", "mean": 8.0 } }],
                "paging": { "next": "https://api.myanimelist.net/v2/users/@me/animelist?offset=1" }
            })))
            .mount(&server)
            .await;

        let provider = MyAnimeListImportListProvider::new(
            HttpClientFactory::new_default(),
            HttpResilience::new(),
            MyAnimeListImportConfig { limit: 1, ..Default::default() },
            Some(SecretString::from("tok".to_string())),
        )
        .with_base_url(Some(server.uri()))
        .unwrap();
        let res = provider.fetch_items(1).await.unwrap();
        assert_eq!(res.items.len(), 1);
        assert!(res.truncated);
    }
}
