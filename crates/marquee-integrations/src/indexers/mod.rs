//! Indexer trait, connection/search contracts, and Prowlarr/Torznab/Newznab module exports.
//!
//! Owns `IndexerClient`, `HttpIndexerClient`, `IndexerConfig`, `IndexerCapabilities`,
//! `SearchQueryParams`, `RawRelease`, and `IndexerError`, re-exporting `client` and `prowlarr`.
//! Does *not* own release scoring, DB indexer records, or grab orchestration (`marquee-core`).
//! Invariant: `IndexerConfig`'s `Debug` impl masks API keys and redacts URL/param secrets.

pub mod client;
pub mod prowlarr;

use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use marquee_domain::{DownloadProtocol, IndexerProtocol, MediaType};

use crate::http::{HttpClientFactory, redact_additional_params, redact_url_secrets};
use crate::resilience::HttpResilience;

pub use client::{
    build_api_url_with_path, fetch_rss_feed, fetch_rss_feed_page, normalize_torznab_flag,
    parse_caps_xml, parse_rss_xml, probe_capabilities, resolve_search_categories,
    sanitize_indexer_search_query, search_indexer,
};
pub use prowlarr::{
    ProwlarrClient, ProwlarrSnapshot, ProwlarrSystemStatus, ProwlarrTag,
    SyncedProwlarrDownloadClient, SyncedProwlarrIndexer, build_client_url, indexer_matches_tags,
    is_masked_secret, is_prowlarr_proxy_url,
};

/// Pure indexer connection & query configuration (replaces v1's SeaORM `indexers::Model` dependency).
#[derive(Clone)]
pub struct IndexerConfig {
    pub id: String,
    pub name: String,
    pub protocol: IndexerProtocol,
    pub base_url: String,
    pub api_path: Option<String>,
    pub api_key: Option<SecretString>,
    pub categories: Vec<i32>,
    pub rate_limit_per_min: Option<u32>,
    pub additional_params: Option<String>,
    pub retention_days: Option<i32>,
    pub allow_insecure_tls: bool,
    pub proxy_url: Option<String>,
}

impl std::fmt::Debug for IndexerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IndexerConfig")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("protocol", &self.protocol)
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("api_path", &self.api_path)
            .field("has_api_key", &self.api_key.is_some())
            .field("categories", &self.categories)
            .field("rate_limit_per_min", &self.rate_limit_per_min)
            .field(
                "additional_params",
                &self
                    .additional_params
                    .as_deref()
                    .map(redact_additional_params),
            )
            .field("retention_days", &self.retention_days)
            .field("allow_insecure_tls", &self.allow_insecure_tls)
            .field(
                "proxy_url",
                &self.proxy_url.as_deref().map(redact_url_secrets),
            )
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct IndexerCategory {
    pub id: i32,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct IndexerCapabilities {
    pub server_title: Option<String>,
    pub supports_search: bool,
    pub supports_movies: bool,
    pub supports_tv: bool,
    pub supports_anime: bool,
    pub categories: Vec<IndexerCategory>,
    /// Supported `t=search` query parameters advertised by `<caps>` (e.g. `["q"]`).
    #[serde(default)]
    pub search_params: Vec<String>,
    /// Supported `t=movie` query parameters advertised by `<caps>` (e.g. `["q", "imdbid", "tmdbid"]`).
    #[serde(default)]
    pub movie_search_params: Vec<String>,
    /// Supported `t=tvsearch` query parameters advertised by `<caps>` (e.g. `["q", "tvdbid", "season", "ep"]`).
    #[serde(default)]
    pub tv_search_params: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct SearchQueryParams {
    pub query: Option<String>,
    /// When `true`, send `query` verbatim to the indexer without automatic punctuation/ampersand
    /// sanitization (used for explicit user-entered interactive query overrides).
    pub raw_query: bool,
    /// When `true` (e.g. interactive search), supplement low-yield structured ID searches (< 5 hits)
    /// with a sanitized title fallback and merge unique results.
    pub supplement_low_yield: bool,
    pub media_type: Option<MediaType>,
    pub year: Option<i32>,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub anidb_id: Option<i32>,
    pub anilist_id: Option<i32>,
    pub season: Option<i32>,
    pub episode: Option<i32>,
    /// Daily show air date (`YYYY-MM-DD`) for `SeriesType::Daily` episode searches.
    pub air_date: Option<String>,
    /// Absolute episode number for anime searches when `SxxExx` yields no results.
    pub absolute_episode: Option<i32>,
    pub categories: Vec<i32>,
    pub limit: Option<usize>,
    /// Zero-based pagination offset for Newznab/Torznab RSS/search paging.
    pub offset: Option<usize>,
    /// When `true`, omits server-side `maxage` and skips client-side retention filtering so
    /// interactive searches can surface and manually override older Usenet releases.
    pub interactive: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RawRelease {
    pub guid: String,
    pub title: String,
    pub download_url: String,
    pub info_url: Option<String>,
    pub protocol: DownloadProtocol,
    pub size_bytes: Option<u64>,
    pub seeders: Option<i32>,
    pub leechers: Option<i32>,
    pub peers: Option<i32>,
    pub grabs: Option<i32>,
    pub info_hash: Option<String>,
    pub published_at: Option<DateTime<Utc>>,
    pub age_hours: Option<f64>,
    pub categories: Vec<i32>,
    pub download_volume_factor: Option<f64>,
    pub is_freeleech: bool,
    pub flags: Vec<String>,
    pub language: Option<String>,
    pub imdb_id: Option<String>,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
}

#[derive(Debug, thiserror::Error)]
pub enum IndexerError {
    #[error("Indexer API error {code}: {description}")]
    ApiError { code: i32, description: String },

    #[error("Indexer rate limited (HTTP 429)")]
    RateLimited { retry_after_secs: Option<u64> },

    #[error("Indexer local rate limit reached: {0}")]
    LocalRateLimited(String),

    #[error("Indexer transient HTTP error {0}")]
    TransientHttp(u16),

    #[error("Indexer returned HTTP {0}")]
    HttpStatus(u16),

    #[error("Blocked indexer URL: {0}")]
    SsrfBlocked(String),

    #[error("Invalid indexer XML response: {0}")]
    InvalidXml(String),

    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl IndexerError {
    pub fn is_fallback_unsupported_param(&self) -> bool {
        matches!(self, Self::ApiError { code: 201..=203, .. })
    }
}

#[async_trait]
pub trait IndexerClient: Send + Sync {
    async fn capabilities(&self) -> Result<IndexerCapabilities>;
    async fn search(&self, query: &SearchQueryParams) -> Result<Vec<RawRelease>>;
    async fn rss(&self, categories: &[i32]) -> Result<Vec<RawRelease>>;
    async fn rss_page(
        &self,
        categories: &[i32],
        offset: usize,
        _limit: usize,
    ) -> Result<Vec<RawRelease>> {
        if offset > 0 {
            return Ok(Vec::new());
        }
        self.rss(categories).await
    }
}

#[derive(Clone)]
pub struct HttpIndexerClient {
    http: HttpClientFactory,
    resilience: HttpResilience,
    config: IndexerConfig,
    capabilities: Option<IndexerCapabilities>,
}

impl HttpIndexerClient {
    pub fn new(http: HttpClientFactory, resilience: HttpResilience, config: IndexerConfig) -> Self {
        Self {
            http,
            resilience,
            config,
            capabilities: None,
        }
    }

    pub fn with_capabilities(mut self, capabilities: Option<IndexerCapabilities>) -> Self {
        self.capabilities = capabilities;
        self
    }

    pub fn config(&self) -> &IndexerConfig {
        &self.config
    }
}

#[async_trait]
impl IndexerClient for HttpIndexerClient {
    async fn capabilities(&self) -> Result<IndexerCapabilities> {
        probe_capabilities(&self.http, &self.resilience, &self.config).await
    }

    async fn search(&self, query: &SearchQueryParams) -> Result<Vec<RawRelease>> {
        client::search_indexer_with_caps(
            &self.http,
            &self.resilience,
            &self.config,
            self.capabilities.as_ref(),
            query,
        )
        .await
    }

    async fn rss(&self, categories: &[i32]) -> Result<Vec<RawRelease>> {
        fetch_rss_feed(&self.http, &self.resilience, &self.config, categories).await
    }

    async fn rss_page(
        &self,
        categories: &[i32],
        offset: usize,
        limit: usize,
    ) -> Result<Vec<RawRelease>> {
        fetch_rss_feed_page(
            &self.http,
            &self.resilience,
            &self.config,
            categories,
            offset,
            limit,
        )
        .await
    }
}
