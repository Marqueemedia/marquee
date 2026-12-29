//! Generic RSS 2.0 & Atom XML import list provider adapter.
//!
//! Owns [`CustomRssImportConfig`] and [`CustomRssImportListProvider`] implementing
//! [`ImportListProvider`] over user-supplied HTTP(S) RSS/Atom URLs using the shared
//! [`super::http_fetch::fetch_feed_bytes`] and [`super::rss_parser::parse_feed_xml`] pipelines.
//! Does *not* own DB persistence or anti-exfiltration credential checks (`marquee-core::import_lists`).
//! Invariants: per-hop DNS SSRF blocking, 4 MiB body ceiling, custom auth header validation,
//! cross-origin secret stripping on redirects, and secret redaction on error paths.

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};

use marquee_domain::{ImportListProviderType, MediaType};

use crate::http::HttpClientFactory;
use crate::resilience::HttpResilience;

use super::http_fetch::{
    FeedFetchOptions, IMPORT_LIST_RATE_LIMIT_RPS, MAX_IMPORT_LIST_RESPONSE_BYTES, fetch_feed_bytes,
    validate_custom_auth_header_name, validate_feed_url,
};
use super::rss_parser::{RssParseOptions, parse_feed_xml};
use super::{ImportListFetchResult, ImportListProvider};

/// Provider-specific configuration stored in `import_lists.config_json` for Custom RSS/Atom feeds.
///
/// The optional secret value for `auth_header_name` is stored encrypted in `import_lists.secret_enc`
/// and never in `config_json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomRssImportConfig {
    pub url: String,
    #[serde(default = "default_custom_rss_media_type")]
    pub default_media_type: MediaType,
    /// Optional HTTP header name for the encrypted secret (e.g. `Authorization` or `X-Api-Key`).
    #[serde(default)]
    pub auth_header_name: Option<String>,
    /// Maximum items to pull per sync (defaults to 200, clamped `1..=500`).
    #[serde(default = "default_custom_rss_limit")]
    pub limit: u32,
}

fn default_custom_rss_media_type() -> MediaType {
    MediaType::Movie
}

fn default_custom_rss_limit() -> u32 {
    200
}

impl Default for CustomRssImportConfig {
    fn default() -> Self {
        Self {
            url: String::new(),
            default_media_type: default_custom_rss_media_type(),
            auth_header_name: None,
            limit: default_custom_rss_limit(),
        }
    }
}

impl CustomRssImportConfig {
    pub fn validate(&self) -> Result<()> {
        if self.limit == 0 {
            bail!("Custom RSS import list limit must be at least 1");
        }
        let _ = validate_feed_url(&self.url, false)?;
        if let Some(name) = self
            .auth_header_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let _ = validate_custom_auth_header_name(name)?;
        }
        Ok(())
    }

    pub fn resolved_auth_header_name(&self) -> &str {
        self.auth_header_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Authorization")
    }
}

/// [`ImportListProvider`] consuming arbitrary RSS 2.0 and Atom XML feeds.
pub struct CustomRssImportListProvider {
    http: HttpClientFactory,
    resilience: HttpResilience,
    config: CustomRssImportConfig,
    auth_header_value: Option<SecretString>,
}

impl CustomRssImportListProvider {
    pub fn new(
        http: HttpClientFactory,
        resilience: HttpResilience,
        config: CustomRssImportConfig,
        auth_header_value: Option<SecretString>,
    ) -> Self {
        Self {
            http,
            resilience,
            config,
            auth_header_value,
        }
    }

    fn auth_header_pair(&self) -> Option<(&str, &SecretString)> {
        self.auth_header_value
            .as_ref()
            .filter(|s| !s.expose_secret().trim().is_empty())
            .map(|sec| (self.config.resolved_auth_header_name(), sec))
    }

    async fn fetch_rss_items(&self, effective_limit: usize) -> Result<ImportListFetchResult> {
        self.config.validate()?;
        let bytes = fetch_feed_bytes(
            &self.http,
            &self.resilience,
            &self.config.url,
            FeedFetchOptions {
                provider_label: "custom_rss",
                rate_limit_rps: IMPORT_LIST_RATE_LIMIT_RPS,
                accept: "application/rss+xml, application/atom+xml, application/xml, text/xml;q=0.9",
                require_https: false,
                allowed_hosts: &[],
                auth_header: self.auth_header_pair(),
                max_bytes: MAX_IMPORT_LIST_RESPONSE_BYTES,
            },
        )
        .await?;

        let xml = String::from_utf8(bytes).context("Custom RSS feed response was not valid UTF-8")?;
        let parsed = parse_feed_xml(
            &xml,
            RssParseOptions {
                default_media_type: self.config.default_media_type,
                require_film_or_id: false,
                extract_description_poster: true,
                scan_description_for_ids: true,
            },
            effective_limit,
        )?;
        Ok(ImportListFetchResult::new(parsed.items, parsed.truncated))
    }
}

#[async_trait]
impl ImportListProvider for CustomRssImportListProvider {
    fn provider_type(&self) -> ImportListProviderType {
        ImportListProviderType::CustomRss
    }

    async fn fetch_items(&self, max_items: usize) -> Result<ImportListFetchResult> {
        let effective_limit = (self.config.limit.clamp(1, 500) as usize).min(max_items.max(1));
        self.fetch_rss_items(effective_limit).await
    }

    async fn test_connection(&self) -> Result<()> {
        let _ = self.fetch_rss_items(5).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    #[tokio::test]
    async fn custom_rss_parses_rss2_atom_guids_and_retries_429() {
        let srv = MockServer::start().await;

        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_c = attempts.clone();
        Mock::given(method("GET"))
            .and(path("/rss2.xml"))
            .and(header("Authorization", "Bearer rss-tok-123"))
            .respond_with(move |_req: &wiremock::Request| {
                if attempts_c.fetch_add(1, Ordering::SeqCst) == 0 {
                    ResponseTemplate::new(429).insert_header("Retry-After", "0")
                } else {
                    ResponseTemplate::new(200).set_body_string(
                        r#"<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0" xmlns:tmdb="https://themoviedb.org">
  <channel>
    <title>Custom RSS Feed</title>
    <item>
      <title>Interstellar (2014)</title>
      <link>https://www.imdb.com/title/tt0816692/</link>
      <guid>imdb://tt0816692</guid>
      <tmdb:movieId>157336</tmdb:movieId>
    </item>
    <item>
      <title>Silo (2023)</title>
      <link>https://www.themoviedb.org/tv/125988</link>
      <guid>tvdb://403245</guid>
    </item>
    <item>
      <title>Fallback Description Film (2020)</title>
      <description><![CDATA[<img data-src="https://lazy.example/placeholder.jpg" src="https://cdn.example/poster.jpg"/> See https://www.imdb.com/title/tt6723592/]]></description>
    </item>
  </channel>
</rss>"#,
                    )
                }
            })
            .mount(&srv)
            .await;

        Mock::given(method("GET"))
            .and(path("/atom.xml"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"<?xml version="1.0" encoding="utf-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title>Atom Feed</title>
  <entry>
    <title>The Bear (2022)</title>
    <id>tvdb://403294</id>
    <link href="https://www.imdb.com/title/tt14452776/" rel="alternate"/>
    <category term="series"/>
  </entry>
</feed>"#,
            ))
            .mount(&srv)
            .await;

        let resilience = HttpResilience::with_retry_delays(
            Duration::from_millis(1),
            Duration::from_millis(50),
            2,
        );
        let rss_provider = CustomRssImportListProvider::new(
            HttpClientFactory::new_default(),
            resilience.clone(),
            CustomRssImportConfig {
                url: format!("{}/rss2.xml", srv.uri()),
                default_media_type: MediaType::Movie,
                auth_header_name: Some("Authorization".to_string()),
                limit: 50,
            },
            Some(SecretString::from("Bearer rss-tok-123".to_string())),
        );
        let rss_items = rss_provider.fetch_items(50).await.unwrap().items;
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(rss_items.len(), 3);
        assert_eq!(rss_items[0].title, "Interstellar");
        assert_eq!(rss_items[0].year, Some(2014));
        assert_eq!(rss_items[0].tmdb_id, Some(157336));
        assert_eq!(rss_items[0].imdb_id.as_deref(), Some("tt0816692"));
        assert_eq!(rss_items[1].media_type, MediaType::Series);
        assert_eq!(rss_items[1].tmdb_id, Some(125988));
        assert_eq!(rss_items[1].tvdb_id, Some(403245));
        assert_eq!(rss_items[2].imdb_id.as_deref(), Some("tt6723592"));
        assert_eq!(
            rss_items[2].poster_url.as_deref(),
            Some("https://cdn.example/poster.jpg"),
            "src= attribute must take precedence over data-src="
        );

        let atom_provider = CustomRssImportListProvider::new(
            HttpClientFactory::new_default(),
            resilience,
            CustomRssImportConfig {
                url: format!("{}/atom.xml", srv.uri()),
                default_media_type: MediaType::Movie,
                auth_header_name: None,
                limit: 50,
            },
            None,
        );
        let atom_items = atom_provider.fetch_items(50).await.unwrap().items;
        assert_eq!(atom_items.len(), 1);
        assert_eq!(atom_items[0].media_type, MediaType::Series);
        assert_eq!(atom_items[0].tvdb_id, Some(403294));
        assert_eq!(atom_items[0].imdb_id.as_deref(), Some("tt14452776"));
    }

    #[tokio::test]
    async fn custom_rss_blocks_ssrf_and_redacts_secrets_on_error() {
        let srv = MockServer::start().await;

        let blocked = CustomRssImportListProvider::new(
            HttpClientFactory::new_default(),
            HttpResilience::new(),
            CustomRssImportConfig {
                url: "http://metadata.google.internal/computeMetadata/v1/".to_string(),
                ..Default::default()
            },
            None,
        );
        assert!(blocked.fetch_items(10).await.is_err());

        Mock::given(method("GET"))
            .and(path("/err.xml"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&srv)
            .await;

        let failing = CustomRssImportListProvider::new(
            HttpClientFactory::new_default(),
            HttpResilience::new(),
            CustomRssImportConfig {
                url: format!("{}/err.xml?apikey=rss-query-secret", srv.uri()),
                auth_header_name: Some("X-Api-Key".to_string()),
                ..Default::default()
            },
            Some(SecretString::from("rss-header-secret".to_string())),
        );
        let err = failing.fetch_items(10).await.unwrap_err().to_string();
        assert!(!err.contains("rss-query-secret"), "query secret leaked: {err}");
        assert!(!err.contains("rss-header-secret"), "header secret leaked: {err}");

        let bad_cfg = serde_json::json!({
            "url": "https://feeds.example/rss.xml",
            "auth_header_value": "Bearer plain-secret"
        });
        assert!(
            crate::lists::validate_provider_config(ImportListProviderType::CustomRss, &bad_cfg)
                .is_err(),
            "custom_rss config must reject plaintext auth_header_value"
        );
    }
}
