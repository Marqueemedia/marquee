//! Trakt import list provider adapter (charts, custom lists, and user feeds).
//!
//! Owns [`TraktImportConfig`], [`TraktImportListKind`], [`TraktMediaScope`], and
//! [`TraktImportListProvider`] over [`TraktClient`]. Does *not* own DB persistence, OAuth storage,
//! or catalog mutations (`marquee-core::import_lists`).
//! Invariants: interleaves movies/shows when `media_scope == All`, keeps constant page sizes, and
//! reports `truncated` when page/item caps stop fetching early.

use std::collections::HashSet;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use marquee_domain::{ImportListProviderType, MediaType};

use crate::metadata::{
    TraktChartType, TraktClient, TraktItem, TraktMediaKind, TraktPeriod, TraktQueryFilters,
    TraktUserFeed, parse_trakt_list_url, validate_trakt_slug_segment,
};

use super::{ExternalListItem, ImportListFetchResult, ImportListProvider};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum TraktImportListKind {
    #[default]
    Chart,
    CustomList,
    User,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum TraktMediaScope {
    #[default]
    All,
    Movie,
    Show,
}

impl TraktMediaScope {
    fn to_kinds(self) -> Vec<TraktMediaKind> {
        match self {
            Self::All => vec![TraktMediaKind::Movie, TraktMediaKind::Show],
            Self::Movie => vec![TraktMediaKind::Movie],
            Self::Show => vec![TraktMediaKind::Show],
        }
    }

    fn to_optional_kind(self) -> Option<TraktMediaKind> {
        match self {
            Self::All => None,
            Self::Movie => Some(TraktMediaKind::Movie),
            Self::Show => Some(TraktMediaKind::Show),
        }
    }
}

/// Provider-specific configuration stored in `import_lists.config_json` for Trakt.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraktImportConfig {
    #[serde(default)]
    pub list_kind: TraktImportListKind,
    #[serde(default)]
    pub chart: Option<TraktChartType>,
    #[serde(default)]
    pub period: Option<TraktPeriod>,
    #[serde(default)]
    pub user_feed: Option<TraktUserFeed>,
    #[serde(default)]
    pub media_scope: TraktMediaScope,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub list_slug: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub genres: Option<String>,
    #[serde(default)]
    pub years: Option<String>,
    #[serde(default)]
    pub rating: Option<String>,
    #[serde(default)]
    pub languages: Option<String>,
    #[serde(default)]
    pub certifications: Option<String>,
    /// Maximum items to pull from Trakt per sync (defaults to 100, capped at 500).
    #[serde(default = "default_trakt_fetch_limit")]
    pub limit: u32,
}

fn default_trakt_fetch_limit() -> u32 {
    100
}

impl Default for TraktImportConfig {
    fn default() -> Self {
        Self {
            list_kind: TraktImportListKind::Chart,
            chart: Some(TraktChartType::Trending),
            period: None,
            user_feed: None,
            media_scope: TraktMediaScope::All,
            username: None,
            list_slug: None,
            url: None,
            genres: None,
            years: None,
            rating: None,
            languages: None,
            certifications: None,
            limit: default_trakt_fetch_limit(),
        }
    }
}

impl TraktImportConfig {
    pub fn validate(&self) -> Result<()> {
        if self.limit == 0 {
            bail!("Trakt import list limit must be at least 1");
        }
        match self.list_kind {
            TraktImportListKind::Chart => {
                if self.chart.is_none() {
                    bail!("Trakt chart list requires a chart type (trending, popular, anticipated, boxoffice, watched, collected, or favorited)");
                }
            }
            TraktImportListKind::CustomList => {
                let _ = self.resolve_custom_list_target()?;
            }
            TraktImportListKind::User => {
                if self.user_feed.is_none() {
                    bail!("Trakt user list requires a user_feed (watchlist, watched, collection, or recommendations)");
                }
                if let Some(u) = self.username.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    validate_trakt_slug_segment(u, "username")?;
                }
            }
        }
        Ok(())
    }

    pub fn resolve_custom_list_target(&self) -> Result<(String, String)> {
        if let (Some(u), Some(s)) = (self.username.as_deref(), self.list_slug.as_deref()) {
            let u = u.trim();
            let s = s.trim();
            if !u.is_empty() && !s.is_empty() {
                validate_trakt_slug_segment(u, "username")?;
                validate_trakt_slug_segment(s, "list_slug")?;
                return Ok((u.to_string(), s.to_string()));
            }
        }
        if let Some(raw) = self
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let parsed = parse_trakt_list_url(raw)?;
            return Ok((parsed.username, parsed.list_slug));
        }
        bail!("Trakt custom list requires username + list_slug or a trakt.tv list URL");
    }

    pub fn query_filters(&self) -> TraktQueryFilters {
        TraktQueryFilters {
            genres: self.genres.clone(),
            years: self.years.clone(),
            rating: self.rating.clone(),
            languages: self.languages.clone(),
            certifications: self.certifications.clone(),
        }
    }

    /// Returns `true` when this list requires an OAuth access token to succeed.
    pub fn requires_oauth(&self) -> bool {
        match self.list_kind {
            TraktImportListKind::User => {
                self.user_feed == Some(TraktUserFeed::Recommendations)
                    || self
                        .username
                        .as_deref()
                        .map(str::trim)
                        .is_none_or(str::is_empty)
            }
            _ => false,
        }
    }
}

pub struct TraktImportListProvider {
    client: TraktClient,
    config: TraktImportConfig,
    access_token: Option<SecretString>,
}

impl TraktImportListProvider {
    pub fn new(
        client: TraktClient,
        config: TraktImportConfig,
        access_token: Option<SecretString>,
    ) -> Self {
        Self {
            client,
            config,
            access_token,
        }
    }

    fn token_ref(&self) -> Option<&str> {
        self.access_token
            .as_ref()
            .map(|s| s.expose_secret().trim())
            .filter(|s| !s.is_empty())
    }
}

fn to_external_item(item: TraktItem, rank: i32) -> ExternalListItem {
    ExternalListItem {
        rank,
        media_type: item.media_type,
        tmdb_id: item.tmdb_id,
        imdb_id: item.imdb_id,
        tvdb_id: item.tvdb_id,
        anilist_id: None,
        mal_id: None,
        title: item.title,
        year: item.year,
        // Trakt forbids hotlinking its CDN; Marquee resolves missing posters from local DB / TMDB.
        poster_url: None,
        overview: item.overview,
        score: item.score,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum TraktDedupKey {
    Tmdb(MediaType, i32),
    Imdb(MediaType, String),
    Tvdb(MediaType, i32),
    Trakt(MediaType, i64),
    TitleYear(MediaType, String, Option<i32>),
}

fn dedup_key(item: &TraktItem) -> TraktDedupKey {
    if let Some(tmdb_id) = item.tmdb_id {
        TraktDedupKey::Tmdb(item.media_type, tmdb_id)
    } else if let Some(imdb_id) = item
        .imdb_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        TraktDedupKey::Imdb(item.media_type, imdb_id.to_ascii_lowercase())
    } else if let Some(tvdb_id) = item.tvdb_id {
        TraktDedupKey::Tvdb(item.media_type, tvdb_id)
    } else if let Some(trakt_id) = item.trakt_id {
        TraktDedupKey::Trakt(item.media_type, trakt_id)
    } else {
        TraktDedupKey::TitleYear(
            item.media_type,
            item.title.trim().to_ascii_lowercase(),
            item.year,
        )
    }
}

fn push_deduped(
    collected: &mut Vec<ExternalListItem>,
    seen: &mut HashSet<TraktDedupKey>,
    item: TraktItem,
    limit: usize,
) {
    if collected.len() >= limit {
        return;
    }
    let key = dedup_key(&item);
    if seen.insert(key) {
        let rank = collected.len() as i32 + 1;
        collected.push(to_external_item(item, rank));
    }
}

fn interleave_buckets(
    buckets: Vec<Vec<TraktItem>>,
    collected: &mut Vec<ExternalListItem>,
    seen: &mut HashSet<TraktDedupKey>,
    limit: usize,
) -> bool {
    let mut overflow = false;
    let max_bucket = buckets.iter().map(Vec::len).max().unwrap_or(0);
    for idx in 0..max_bucket {
        for bucket in &buckets {
            if let Some(item) = bucket.get(idx) {
                if collected.len() >= limit {
                    overflow = true;
                } else {
                    push_deduped(collected, seen, item.clone(), limit);
                }
            }
        }
        if overflow {
            break;
        }
    }
    overflow
}

#[async_trait]
impl ImportListProvider for TraktImportListProvider {
    fn provider_type(&self) -> ImportListProviderType {
        ImportListProviderType::Trakt
    }

    async fn fetch_items(&self, max_items: usize) -> Result<ImportListFetchResult> {
        const MAX_PAGES: u32 = 5;
        self.config.validate()?;
        let effective_limit = (self.config.limit.clamp(1, 500) as usize).min(max_items.max(1));
        let mut collected = Vec::with_capacity(effective_limit.min(100));
        let mut seen = HashSet::new();
        let mut truncated = false;

        match self.config.list_kind {
            TraktImportListKind::Chart => {
                let chart = self
                    .config
                    .chart
                    .context("Missing Trakt chart type")?;
                let filters = self.config.query_filters();
                let kinds = if chart == TraktChartType::Boxoffice {
                    vec![TraktMediaKind::Movie]
                } else {
                    self.config.media_scope.to_kinds()
                };
                let per_kind_limit = if kinds.len() > 1 {
                    effective_limit.div_ceil(kinds.len())
                } else {
                    effective_limit
                };

                let mut buckets: Vec<Vec<TraktItem>> = Vec::with_capacity(kinds.len());
                let page_size = per_kind_limit.clamp(10, 100) as u32;
                for kind in kinds {
                    let mut bucket = Vec::new();
                    let mut page = 1u32;
                    while bucket.len() < per_kind_limit && page <= MAX_PAGES {
                        let resp = self
                            .client
                            .fetch_chart(
                                kind,
                                chart,
                                self.config.period,
                                &filters,
                                page,
                                page_size,
                            )
                            .await?;
                        if resp.raw_count == 0 {
                            break;
                        }
                        bucket.extend(resp.items);
                        let more_pages = resp
                            .page_count
                            .map(|pc| page < pc)
                            .unwrap_or((resp.raw_count as u32) >= page_size);
                        if !more_pages {
                            break;
                        }
                        if bucket.len() >= per_kind_limit || page >= MAX_PAGES {
                            truncated = true;
                            break;
                        }
                        page += 1;
                    }
                    if bucket.len() > per_kind_limit {
                        truncated = true;
                        bucket.truncate(per_kind_limit);
                    }
                    buckets.push(bucket);
                }
                // Interleave movies & shows when media_scope == All so Discover shelves stay balanced.
                truncated |=
                    interleave_buckets(buckets, &mut collected, &mut seen, effective_limit);
            }
            TraktImportListKind::CustomList => {
                let (username, list_slug) = self.config.resolve_custom_list_target()?;
                let media_opt = self.config.media_scope.to_optional_kind();
                let page_size = effective_limit.clamp(10, 100) as u32;
                let mut page = 1u32;
                while collected.len() < effective_limit && page <= MAX_PAGES {
                    let resp = self
                        .client
                        .fetch_custom_list(
                            &username,
                            &list_slug,
                            media_opt,
                            self.token_ref(),
                            page,
                            page_size,
                        )
                        .await?;
                    if resp.raw_count == 0 {
                        break;
                    }
                    for item in resp.items {
                        if collected.len() >= effective_limit {
                            truncated = true;
                            break;
                        }
                        push_deduped(&mut collected, &mut seen, item, effective_limit);
                    }
                    let more_pages = resp
                        .page_count
                        .map(|pc| page < pc)
                        .unwrap_or((resp.raw_count as u32) >= page_size);
                    if !more_pages {
                        break;
                    }
                    if collected.len() >= effective_limit || page >= MAX_PAGES {
                        truncated = true;
                        break;
                    }
                    page += 1;
                }
            }
            TraktImportListKind::User => {
                let feed = self
                    .config
                    .user_feed
                    .context("Missing Trakt user_feed")?;
                let tok = self.token_ref();
                if self.config.requires_oauth() && tok.is_none() {
                    bail!("This Trakt user list requires connecting a Trakt account via OAuth");
                }
                let kinds = self.config.media_scope.to_kinds();
                let per_kind_limit = if kinds.len() > 1 {
                    effective_limit.div_ceil(kinds.len())
                } else {
                    effective_limit
                };
                let page_size = per_kind_limit.clamp(10, 100) as u32;
                let mut buckets: Vec<Vec<TraktItem>> = Vec::with_capacity(kinds.len());
                for kind in kinds {
                    let mut bucket = Vec::new();
                    let mut page = 1u32;
                    while bucket.len() < per_kind_limit && page <= MAX_PAGES {
                        let resp = self
                            .client
                            .fetch_user_feed(
                                feed,
                                self.config.username.as_deref(),
                                kind,
                                tok,
                                page,
                                page_size,
                            )
                            .await?;
                        if resp.raw_count == 0 {
                            break;
                        }
                        bucket.extend(resp.items);
                        let more_pages = resp
                            .page_count
                            .map(|pc| page < pc)
                            .unwrap_or((resp.raw_count as u32) >= page_size);
                        if !more_pages {
                            break;
                        }
                        if bucket.len() >= per_kind_limit || page >= MAX_PAGES {
                            truncated = true;
                            break;
                        }
                        page += 1;
                    }
                    if bucket.len() > per_kind_limit {
                        truncated = true;
                        bucket.truncate(per_kind_limit);
                    }
                    buckets.push(bucket);
                }
                // Interleave movies & shows when media_scope == All so movies never starve shows.
                truncated |=
                    interleave_buckets(buckets, &mut collected, &mut seen, effective_limit);
            }
        }

        Ok(ImportListFetchResult::new(collected, truncated))
    }

    async fn test_connection(&self) -> Result<()> {
        let _ = self.fetch_items(5).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::http::HttpClientFactory;

    use super::*;

    #[tokio::test]
    async fn trakt_custom_list_and_private_oauth_fetch() {
        let srv = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/users/alice/lists/favorites/items/movies,shows"))
            .and(header("trakt-api-key", "cid-1"))
            .and(header("authorization", "Bearer tok-xyz"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("x-pagination-page-count", "1")
                    .set_body_json(serde_json::json!([
                        {
                            "rank": 1,
                            "type": "movie",
                            "movie": {
                                "title": "The Matrix",
                                "year": 1999,
                                "ids": { "trakt": 481, "tmdb": 603, "imdb": "tt0133093" },
                                "rating": 8.7
                            }
                        },
                        {
                            "rank": 2,
                            "type": "show",
                            "show": {
                                "title": "Severance",
                                "year": 2022,
                                "ids": { "trakt": 158947, "tmdb": 95396, "tvdb": 371980, "imdb": "tt11280740" },
                                "rating": 8.6
                            }
                        }
                    ])),
            )
            .mount(&srv)
            .await;

        let client = TraktClient::new(
            HttpClientFactory::new_default(),
            &srv.uri(),
            SecretString::from("cid-1".to_string()),
            None,
        )
        .unwrap();

        let provider = TraktImportListProvider::new(
            client,
            TraktImportConfig {
                list_kind: TraktImportListKind::CustomList,
                url: Some("https://trakt.tv/users/alice/lists/favorites".to_string()),
                limit: 25,
                ..Default::default()
            },
            Some(SecretString::from("tok-xyz".to_string())),
        );

        let items = provider.fetch_items(25).await.unwrap().items;
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].media_type, MediaType::Movie);
        assert_eq!(items[0].tmdb_id, Some(603));
        assert_eq!(items[1].media_type, MediaType::Series);
        assert_eq!(items[1].tvdb_id, Some(371980));
        assert!(items[0].poster_url.is_none());
    }

    #[tokio::test]
    async fn custom_list_pagination_keeps_constant_page_size_across_pages() {
        use wiremock::matchers::query_param;

        let srv = MockServer::start().await;

        let page1_body: Vec<serde_json::Value> = (1..=100)
            .map(|i| {
                serde_json::json!({
                    "rank": i,
                    "type": "movie",
                    "movie": { "title": format!("Movie {i}"), "year": 2020, "ids": { "tmdb": 1000 + i } }
                })
            })
            .collect();
        let page2_body: Vec<serde_json::Value> = (101..=125)
            .map(|i| {
                serde_json::json!({
                    "rank": i,
                    "type": "movie",
                    "movie": { "title": format!("Movie {i}"), "year": 2020, "ids": { "tmdb": 1000 + i } }
                })
            })
            .collect();

        Mock::given(method("GET"))
            .and(path("/users/alice/lists/big/items/movies,shows"))
            .and(query_param("page", "1"))
            .and(query_param("limit", "100"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("x-pagination-page-count", "2")
                    .set_body_json(page1_body),
            )
            .mount(&srv)
            .await;

        // Must keep limit=100 on page 2 (shrinking to limit=20 would re-fetch items 21-40).
        Mock::given(method("GET"))
            .and(path("/users/alice/lists/big/items/movies,shows"))
            .and(query_param("page", "2"))
            .and(query_param("limit", "100"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("x-pagination-page-count", "2")
                    .set_body_json(page2_body),
            )
            .mount(&srv)
            .await;

        let client = TraktClient::new(
            HttpClientFactory::new_default(),
            &srv.uri(),
            SecretString::from("cid-1".to_string()),
            None,
        )
        .unwrap();

        let provider = TraktImportListProvider::new(
            client,
            TraktImportConfig {
                list_kind: TraktImportListKind::CustomList,
                url: Some("alice/big".to_string()),
                limit: 120,
                ..Default::default()
            },
            None,
        );

        let items = provider.fetch_items(120).await.unwrap().items;
        assert_eq!(items.len(), 120);
        assert_eq!(items[0].tmdb_id, Some(1001));
        assert_eq!(items[119].tmdb_id, Some(1120));
    }

    #[tokio::test]
    async fn user_feed_all_scope_interleaves_movies_and_shows_without_starving_shows() {
        let srv = MockServer::start().await;

        let movies_body: Vec<serde_json::Value> = (1..=10)
            .map(|i| {
                serde_json::json!({
                    "plays": 1,
                    "movie": { "title": format!("Movie {i}"), "year": 2022, "ids": { "tmdb": 2000 + i } }
                })
            })
            .collect();
        let shows_body: Vec<serde_json::Value> = (1..=10)
            .map(|i| {
                serde_json::json!({
                    "plays": 1,
                    "show": { "title": format!("Show {i}"), "year": 2022, "ids": { "tmdb": 3000 + i } }
                })
            })
            .collect();

        Mock::given(method("GET"))
            .and(path("/sync/watched/movies"))
            .respond_with(ResponseTemplate::new(200).set_body_json(movies_body))
            .mount(&srv)
            .await;

        Mock::given(method("GET"))
            .and(path("/sync/watched/shows"))
            .respond_with(ResponseTemplate::new(200).set_body_json(shows_body))
            .mount(&srv)
            .await;

        let client = TraktClient::new(
            HttpClientFactory::new_default(),
            &srv.uri(),
            SecretString::from("cid-1".to_string()),
            None,
        )
        .unwrap();

        let provider = TraktImportListProvider::new(
            client,
            TraktImportConfig {
                list_kind: TraktImportListKind::User,
                user_feed: Some(TraktUserFeed::Watched),
                media_scope: TraktMediaScope::All,
                limit: 5,
                ..Default::default()
            },
            Some(SecretString::from("tok-1".to_string())),
        );

        let items = provider.fetch_items(5).await.unwrap().items;
        assert_eq!(items.len(), 5);
        assert_eq!(
            items.iter().filter(|i| i.media_type == MediaType::Movie).count(),
            3
        );
        assert_eq!(
            items.iter().filter(|i| i.media_type == MediaType::Series).count(),
            2
        );
    }
}
