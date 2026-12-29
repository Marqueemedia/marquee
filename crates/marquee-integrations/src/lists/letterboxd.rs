//! Official public Letterboxd RSS feed import list provider (zero HTML scraping).
//!
//! Owns [`LetterboxdImportConfig`], [`parse_letterboxd_username`], and
//! [`LetterboxdImportListProvider`] implementing [`ImportListProvider`] over Letterboxd's
//! official `https://letterboxd.com/{username}/rss/` XML feed via [`super::rss_parser::parse_feed_xml`].
//! Does *not* scrape HTML list pages or own DB persistence (`marquee-core::import_lists`).
//! Invariants: strict `^[a-zA-Z0-9_-]{1,64}$` username validation, `letterboxd.com` host allowlist,
//! 4 MiB response cap, and safe `https://`-only poster URL extraction.

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use url::Url;

use marquee_domain::{ImportListProviderType, MediaType};

use crate::http::HttpClientFactory;
use crate::resilience::HttpResilience;

use super::http_fetch::{
    FeedFetchOptions, MAX_IMPORT_LIST_RESPONSE_BYTES, fetch_feed_bytes,
};
use super::rss_parser::{RssParseOptions, parse_feed_xml};
use super::{ImportListFetchResult, ImportListProvider};

const DEFAULT_LETTERBOXD_BASE_URL: &str = "https://letterboxd.com";
const LETTERBOXD_ALLOWED_HOSTS: &[&str] = &["letterboxd.com", "www.letterboxd.com"];
const LETTERBOXD_RATE_LIMIT_RPS: u32 = 2;

/// Provider-specific configuration stored in `import_lists.config_json` for Letterboxd RSS feeds.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LetterboxdImportConfig {
    /// Letterboxd public username (e.g. `dave`, validated against `^[a-zA-Z0-9_-]{1,64}$`).
    #[serde(default)]
    pub username: Option<String>,
    /// Optional pasted profile or RSS URL (`https://letterboxd.com/<username>/` or `/rss/`).
    #[serde(default)]
    pub url: Option<String>,
    /// Maximum items to pull per sync (defaults to 100, clamped `1..=500`).
    #[serde(default = "default_letterboxd_limit")]
    pub limit: u32,
}

fn default_letterboxd_limit() -> u32 {
    100
}

impl Default for LetterboxdImportConfig {
    fn default() -> Self {
        Self {
            username: None,
            url: None,
            limit: default_letterboxd_limit(),
        }
    }
}

/// Validates and extracts a Letterboxd username from either a bare username or an official
/// `https://letterboxd.com/<username>/` (or `/rss/`) URL. Rejects `/list/` HTML URLs because
/// HTML scraping of `letterboxd.com` is intentionally prohibited.
pub fn parse_letterboxd_username(raw: &str) -> Result<String> {
    let trimmed = raw.trim().trim_start_matches('@');
    if trimmed.is_empty() {
        bail!("Letterboxd username is required");
    }

    let bytes = trimmed.as_bytes();
    let candidate = if bytes.len() >= 7
        && (bytes[..7].eq_ignore_ascii_case(b"http://")
            || (bytes.len() >= 8 && bytes[..8].eq_ignore_ascii_case(b"https://")))
    {
        let parsed = Url::parse(trimmed).context("Invalid Letterboxd URL")?;
        let host = parsed
            .host_str()
            .context("Letterboxd URL is missing a host")?
            .trim_end_matches('.');
        if !LETTERBOXD_ALLOWED_HOSTS
            .iter()
            .any(|h| host.eq_ignore_ascii_case(h))
        {
            bail!("Letterboxd URL must point to letterboxd.com");
        }
        let segs: Vec<&str> = parsed
            .path_segments()
            .map(|s| s.filter(|p| !p.is_empty()).collect())
            .unwrap_or_default();
        match segs.as_slice() {
            [user] => (*user).to_string(),
            [user, second] if second.eq_ignore_ascii_case("rss") => (*user).to_string(),
            [_, second, ..] if second.eq_ignore_ascii_case("list") => {
                bail!(
                    "Letterboxd HTML list pages are not supported (HTML scraping is disabled); \
                     provide a Letterboxd username for their official public RSS feed, or sync Letterboxd lists via MDBList"
                );
            }
            _ => {
                bail!(
                    "Unsupported Letterboxd URL; provide a username or https://letterboxd.com/<username>/rss/"
                );
            }
        }
    } else {
        trimmed.to_string()
    };

    if candidate.is_empty()
        || candidate.len() > 64
        || !candidate
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        bail!(
            "Letterboxd username must be 1–64 characters containing only letters, numbers, '_' or '-'"
        );
    }

    Ok(candidate)
}

impl LetterboxdImportConfig {
    pub fn validate(&self) -> Result<()> {
        if self.limit == 0 {
            bail!("Letterboxd import list limit must be at least 1");
        }
        let _ = self.resolve_username()?;
        Ok(())
    }

    pub fn resolve_username(&self) -> Result<String> {
        if let Some(u) = self
            .username
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return parse_letterboxd_username(u);
        }
        if let Some(u) = self.url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return parse_letterboxd_username(u);
        }
        bail!("Letterboxd config requires a username or https://letterboxd.com/<username>/rss/ URL");
    }
}

/// [`ImportListProvider`] consuming Letterboxd's official public `/rss/` XML feed.
pub struct LetterboxdImportListProvider {
    http: HttpClientFactory,
    resilience: HttpResilience,
    config: LetterboxdImportConfig,
    #[cfg(test)]
    base_url_override: Option<String>,
}

impl LetterboxdImportListProvider {
    pub fn new(
        http: HttpClientFactory,
        resilience: HttpResilience,
        config: LetterboxdImportConfig,
    ) -> Self {
        Self {
            http,
            resilience,
            config,
            #[cfg(test)]
            base_url_override: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_base_url_override(mut self, base_url: impl Into<String>) -> Self {
        self.base_url_override = Some(base_url.into().trim().trim_end_matches('/').to_string());
        self
    }

    async fn fetch_rss_items(&self, effective_limit: usize) -> Result<ImportListFetchResult> {
        let username = self.config.resolve_username()?;

        #[cfg(test)]
        let (feed_url, require_https, allowed_hosts): (String, bool, &[&str]) =
            if let Some(ref base) = self.base_url_override {
                (format!("{base}/{username}/rss/"), false, &[])
            } else {
                (
                    format!("{DEFAULT_LETTERBOXD_BASE_URL}/{username}/rss/"),
                    true,
                    LETTERBOXD_ALLOWED_HOSTS,
                )
            };

        #[cfg(not(test))]
        let (feed_url, require_https, allowed_hosts): (String, bool, &[&str]) = (
            format!("{DEFAULT_LETTERBOXD_BASE_URL}/{username}/rss/"),
            true,
            LETTERBOXD_ALLOWED_HOSTS,
        );

        let bytes = fetch_feed_bytes(
            &self.http,
            &self.resilience,
            &feed_url,
            FeedFetchOptions {
                provider_label: "letterboxd",
                rate_limit_rps: LETTERBOXD_RATE_LIMIT_RPS,
                accept: "application/rss+xml, application/xml, text/xml;q=0.9",
                require_https,
                allowed_hosts,
                auth_header: None,
                max_bytes: MAX_IMPORT_LIST_RESPONSE_BYTES,
            },
        )
        .await?;

        let xml = String::from_utf8(bytes)
            .context("Letterboxd RSS feed response was not valid UTF-8")?;
        let parsed = parse_feed_xml(
            &xml,
            RssParseOptions {
                default_media_type: MediaType::Movie,
                require_film_or_id: true,
                extract_description_poster: true,
                scan_description_for_ids: false,
            },
            effective_limit,
        )?;
        Ok(ImportListFetchResult::new(parsed.items, parsed.truncated))
    }
}

#[async_trait]
impl ImportListProvider for LetterboxdImportListProvider {
    fn provider_type(&self) -> ImportListProviderType {
        ImportListProviderType::Letterboxd
    }

    async fn fetch_items(&self, max_items: usize) -> Result<ImportListFetchResult> {
        self.config.validate()?;
        let effective_limit = (self.config.limit.clamp(1, 500) as usize).min(max_items.max(1));
        self.fetch_rss_items(effective_limit).await
    }

    async fn test_connection(&self) -> Result<()> {
        self.config.validate()?;
        let _ = self.fetch_rss_items(5).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    #[test]
    fn validates_letterboxd_usernames_and_rejects_html_list_urls() {
        assert_eq!(parse_letterboxd_username("alice_99").unwrap(), "alice_99");
        assert_eq!(
            parse_letterboxd_username("https://letterboxd.com/alice-film/").unwrap(),
            "alice-film"
        );
        assert_eq!(
            parse_letterboxd_username("https://www.letterboxd.com/alice/rss/").unwrap(),
            "alice"
        );
        assert_eq!(
            parse_letterboxd_username("HTTPS://WWW.LETTERBOXD.COM/alice/rss/").unwrap(),
            "alice"
        );
        assert!(parse_letterboxd_username("https://letterboxd.com/alice/list/top-10/").is_err());
        assert!(parse_letterboxd_username("https://evil.example/alice/rss/").is_err());
        assert!(parse_letterboxd_username("../etc/passwd").is_err());
        assert!(parse_letterboxd_username("bad user!").is_err());
        // Multi-byte UTF-8 inputs whose byte offsets 7/8 fall mid-codepoint must never panic.
        for non_ascii in ["🎬🎬", "日本語ユーザー", "cafééé"] {
            assert!(
                parse_letterboxd_username(non_ascii).is_err(),
                "expected non-ASCII username {non_ascii:?} to error cleanly"
            );
        }
        assert!(
            LetterboxdImportConfig {
                username: Some("alice".to_string()),
                url: None,
                limit: 0,
            }
            .validate()
            .is_err()
        );
    }

    #[tokio::test]
    async fn letterboxd_fetches_official_rss_parses_namespaces_and_retries_429() {
        let srv = MockServer::start().await;

        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_c = attempts.clone();
        Mock::given(method("GET"))
            .and(path("/cinephile/rss/"))
            .respond_with(move |_req: &wiremock::Request| {
                if attempts_c.fetch_add(1, Ordering::SeqCst) == 0 {
                    ResponseTemplate::new(429).insert_header("Retry-After", "0")
                } else {
                    ResponseTemplate::new(200).set_body_string(
                        r#"<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0" xmlns:letterboxd="https://letterboxd.com" xmlns:tmdb="https://themoviedb.org">
  <channel>
    <title>Letterboxd - cinephile</title>
    <item>
      <title>Arrival, 2016 - ★★★★★</title>
      <link>https://letterboxd.com/cinephile/film/arrival-2016/</link>
      <pubDate>Tue, 14 May 2024 18:00:00 +0000</pubDate>
      <letterboxd:filmTitle>Arrival</letterboxd:filmTitle>
      <letterboxd:filmYear>2016</letterboxd:filmYear>
      <letterboxd:memberRating>5.0</letterboxd:memberRating>
      <tmdb:movieId>329865</tmdb:movieId>
      <description><![CDATA[<p><img src="https://a.ltrbxd.com/resized/arrival.jpg"/></p><p>Linguistics and time; reminded me of https://www.imdb.com/title/tt0133093/.</p>]]></description>
    </item>
    <item>
      <title>Unsafe Poster Film, 2020</title>
      <letterboxd:filmTitle>Unsafe Poster Film</letterboxd:filmTitle>
      <letterboxd:filmYear>2020</letterboxd:filmYear>
      <tmdb:movieId>55555</tmdb:movieId>
      <description><![CDATA[<p><img src="http://insecure.example/x.jpg"/></p><script>alert(1)</script>]]></description>
    </item>
    <item>
      <title>My 2024 Ranked List</title>
      <link>https://letterboxd.com/cinephile/list/2024-ranked/</link>
      <description><![CDATA[<p>Not a film item.</p>]]></description>
    </item>
  </channel>
</rss>"#,
                    )
                }
            })
            .mount(&srv)
            .await;

        let resilience = HttpResilience::with_retry_delays(
            Duration::from_millis(1),
            Duration::from_millis(50),
            2,
        );
        let provider = LetterboxdImportListProvider::new(
            HttpClientFactory::new_default(),
            resilience,
            LetterboxdImportConfig {
                url: Some("https://letterboxd.com/cinephile/".to_string()),
                limit: 50,
                ..Default::default()
            },
        )
        .with_base_url_override(srv.uri());

        let items = provider.fetch_items(50).await.unwrap().items;
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "Arrival");
        assert_eq!(items[0].year, Some(2016));
        assert_eq!(items[0].tmdb_id, Some(329865));
        assert_eq!(
            items[0].imdb_id, None,
            "review prose mentioning another film's IMDb URL must not pollute structured tmdb:movieId"
        );
        assert_eq!(items[0].score, Some(100.0));
        assert_eq!(
            items[0].poster_url.as_deref(),
            Some("https://a.ltrbxd.com/resized/arrival.jpg")
        );
        assert_eq!(items[1].tmdb_id, Some(55555));
        assert!(items[1].poster_url.is_none(), "http:// poster must be rejected");
    }
}
