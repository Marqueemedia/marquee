//! System-wide Plex Watchlist import list provider adapter (`token` Discover API + `rss` feed).
//!
//! Owns [`PlexImportConfig`], [`PlexImportMode`], [`validate_plex_rss_url`], and
//! [`PlexImportListProvider`] over [`PlexWatchlistClient`] and [`super::rss_parser::parse_feed_xml`].
//! Invariants: both `X-Plex-Token` and secret `https://rss.plex.tv/<token>` URLs live strictly
//! in encrypted `import_lists.secret_enc`, are scrubbed on errors, and report `truncated`.

use anyhow::{Result, bail};
use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use url::Url;
use utoipa::ToSchema;

use marquee_domain::{ImportListProviderType, MediaType};

use crate::http::{HttpClientFactory, is_ssrf_blocked_error};
#[cfg(test)]
use crate::http::same_url_origin;
use crate::media_servers::{PlexWatchlistClient, PlexWatchlistError};
use crate::resilience::{CircuitBreakerOpenError, ClassifiedHttpError, HttpResilience};

use super::http_fetch::{
    FeedFetchOptions, MAX_IMPORT_LIST_RESPONSE_BYTES, fetch_feed_bytes, sanitize_https_poster_url,
    scrub_secret_text, validate_feed_url,
};
use super::rss_parser::{RssParseOptions, parse_feed_xml};
use super::{ExternalListItem, ImportListFetchResult, ImportListProvider};

const PLEX_RSS_ALLOWED_HOSTS: &[&str] = &["rss.plex.tv"];
const PLEX_RSS_RATE_LIMIT_RPS: u32 = 2;
const MAX_PLEX_METADATA_GUID_LOOKUPS: usize = 25;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum PlexImportMode {
    #[default]
    Token,
    Rss,
}

/// Provider-specific configuration stored in `import_lists.config_json` for system-wide Plex lists.
///
/// Both the `X-Plex-Token` (in `token` mode) and the secret Plex Watchlist RSS URL (in `rss` mode)
/// are stored encrypted in `import_lists.secret_enc` via `secret_override` and are forbidden in
/// `config_json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlexImportConfig {
    #[serde(default)]
    pub mode: PlexImportMode,
    /// Maximum items to pull per sync (defaults to 200, clamped `1..=500`).
    #[serde(default = "default_plex_limit")]
    pub limit: u32,
}

fn default_plex_limit() -> u32 {
    200
}

impl Default for PlexImportConfig {
    fn default() -> Self {
        Self {
            mode: PlexImportMode::Token,
            limit: default_plex_limit(),
        }
    }
}

impl PlexImportConfig {
    pub fn validate(&self) -> Result<()> {
        if self.limit == 0 {
            bail!("Plex import list limit must be at least 1");
        }
        Ok(())
    }
}

fn decode_percent_segment(seg: &str) -> String {
    let bytes = seg.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex_str, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn scrub_plex_rss_text(raw: &str, secret_url: &SecretString) -> String {
    let mut scrubbed = scrub_secret_text(raw, Some(secret_url));
    if let Ok(parsed) = Url::parse(secret_url.expose_secret().trim())
        && let Some(segs) = parsed.path_segments()
    {
        for seg in segs {
            let trimmed = seg.trim();
            if trimmed.len() >= 4 && scrubbed.contains(trimmed) {
                scrubbed = scrubbed.replace(trimmed, "REDACTED");
            }
            let decoded = decode_percent_segment(trimmed);
            let decoded_trim = decoded.trim();
            if decoded_trim.len() >= 4 && scrubbed.contains(decoded_trim) {
                scrubbed = scrubbed.replace(decoded_trim, "REDACTED");
            }
        }
    }
    scrubbed
}

fn scrub_plex_rss_error(err: anyhow::Error, secret_url: &SecretString) -> anyhow::Error {
    if is_ssrf_blocked_error(err.as_ref()) {
        return err;
    }
    if let Some(classified) = err.downcast_ref::<ClassifiedHttpError>() {
        let mut scrubbed = classified.clone();
        scrubbed.message = scrub_plex_rss_text(&classified.message, secret_url);
        return anyhow::Error::new(scrubbed);
    }
    if err.downcast_ref::<CircuitBreakerOpenError>().is_some() {
        return err;
    }
    anyhow::anyhow!("{}", scrub_plex_rss_text(&err.to_string(), secret_url))
}

/// Validates an official Plex Watchlist RSS URL (`https://rss.plex.tv/<token>`), strictly
/// requiring `https://`, default port 443, the `rss.plex.tv` host allowlist, and a non-empty token path.
pub fn validate_plex_rss_url(raw: &str) -> Result<Url> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("Plex Watchlist RSS URL is required");
    }
    let preliminary = Url::parse(trimmed).map_err(|_| anyhow::anyhow!("Invalid Plex Watchlist RSS URL"))?;
    if preliminary.scheme() != "https" {
        // Static error message so a malformed secret is never echoed back as a URL scheme.
        bail!("Plex Watchlist RSS URL must use https://");
    }
    let parsed = validate_feed_url(trimmed, true)?;
    let host = parsed
        .host_str()
        .map(|h| h.trim_end_matches('.'))
        .unwrap_or("");
    if !host.eq_ignore_ascii_case("rss.plex.tv") {
        bail!("Plex Watchlist RSS URL must use the official https://rss.plex.tv/ host");
    }
    if parsed.port().is_some_and(|p| p != 443) {
        bail!("Plex Watchlist RSS URL must use default HTTPS port 443");
    }
    let has_path_token = parsed
        .path_segments()
        .is_some_and(|mut segs| segs.any(|s| !decode_percent_segment(s).trim().is_empty()));
    if !has_path_token {
        bail!("Plex Watchlist RSS URL is missing its feed token path");
    }
    Ok(parsed)
}

/// [`ImportListProvider`] for system-wide Plex Watchlists (`token` Discover API or `rss` feed).
pub struct PlexImportListProvider {
    http: HttpClientFactory,
    resilience: HttpResilience,
    config: PlexImportConfig,
    secret: Option<SecretString>,
    client_identifier: String,
    discover_base_url: Option<String>,
    #[cfg(test)]
    rss_test_origin: Option<String>,
}

impl PlexImportListProvider {
    pub fn new(
        http: HttpClientFactory,
        resilience: HttpResilience,
        config: PlexImportConfig,
        secret: Option<SecretString>,
        client_identifier: String,
    ) -> Self {
        Self {
            http,
            resilience,
            config,
            secret,
            client_identifier,
            discover_base_url: None,
            #[cfg(test)]
            rss_test_origin: None,
        }
    }

    /// Overrides the Plex Discover API base URL (intended for tests with wiremock).
    pub fn with_discover_base_url(mut self, base_url: Option<String>) -> Self {
        self.discover_base_url = base_url
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty());
        self
    }

    /// Overrides the allowed RSS origin strictly inside unit tests so `wiremock` can be exercised
    /// without relaxing the production `https://rss.plex.tv/` allowlist.
    #[cfg(test)]
    pub(crate) fn with_rss_test_origin(mut self, origin: impl Into<String>) -> Self {
        self.rss_test_origin = Some(origin.into());
        self
    }

    fn require_secret(&self) -> Result<&SecretString> {
        let Some(ref sec) = self.secret else {
            match self.config.mode {
                PlexImportMode::Token => bail!("Plex token mode requires an X-Plex-Token secret"),
                PlexImportMode::Rss => {
                    bail!("Plex RSS mode requires an encrypted https://rss.plex.tv/... URL")
                }
            }
        };
        if sec.expose_secret().trim().is_empty() {
            match self.config.mode {
                PlexImportMode::Token => bail!("Plex X-Plex-Token cannot be empty"),
                PlexImportMode::Rss => bail!("Plex Watchlist RSS URL cannot be empty"),
            }
        }
        Ok(sec)
    }

    async fn fetch_via_token(
        &self,
        effective_limit: usize,
        max_pages: usize,
    ) -> Result<ImportListFetchResult> {
        let raw_token = self.require_secret()?;
        let token = SecretString::from(raw_token.expose_secret().trim().to_string());
        let mut client = PlexWatchlistClient::new(self.http.clone(), self.resilience.clone())
            .with_max_pages(max_pages);
        if let Some(ref base_url) = self.discover_base_url {
            client = client.with_base_url(base_url.clone());
        }

        let fetched = client
            .fetch_watchlist(&token, &self.client_identifier)
            .await
            .map_err(|e| anyhow::anyhow!("{}", scrub_secret_text(&e.to_string(), Some(&token))))?;

        let truncated = fetched.truncated || fetched.entries.len() > effective_limit;
        let mut items = Vec::with_capacity(fetched.entries.len().min(effective_limit));
        let mut metadata_lookups = 0usize;
        let mut auth_failed = false;

        for entry in fetched.entries.into_iter().take(effective_limit) {
            let mut guids = entry.guids;
            if !auth_failed
                && guids.tmdb_id.is_none()
                && guids.imdb_id.is_none()
                && guids.tvdb_id.is_none()
                && metadata_lookups < MAX_PLEX_METADATA_GUID_LOOKUPS
            {
                metadata_lookups += 1;
                match client
                    .fetch_metadata_guids(&token, &self.client_identifier, &entry.rating_key)
                    .await
                {
                    Ok(resolved) => guids = resolved,
                    Err(PlexWatchlistError::Unauthorized(_)) => {
                        auth_failed = true;
                    }
                    Err(_) => {}
                }
            }
            let rank = items.len() as i32 + 1;
            let safe_poster = entry
                .poster_url
                .as_deref()
                .and_then(sanitize_https_poster_url);
            items.push(ExternalListItem {
                rank,
                media_type: entry.media_type,
                tmdb_id: guids.tmdb_id,
                imdb_id: guids.imdb_id,
                tvdb_id: guids.tvdb_id,
                anilist_id: None,
                mal_id: None,
                title: entry.title,
                year: entry.year,
                poster_url: safe_poster,
                overview: None,
                score: None,
            });
        }
        Ok(ImportListFetchResult::new(items, truncated))
    }

    async fn fetch_via_rss(&self, effective_limit: usize) -> Result<ImportListFetchResult> {
        let secret_url = self.require_secret()?;
        let raw_url = secret_url.expose_secret().trim();

        #[cfg(test)]
        let (require_https, allowed_hosts): (bool, &[&str]) =
            if let Some(ref test_origin) = self.rss_test_origin {
                if !same_url_origin(raw_url, test_origin) {
                    bail!("Plex RSS test URL did not match configured test origin");
                }
                (false, &[])
            } else {
                let _ = validate_plex_rss_url(raw_url)
                    .map_err(|e| scrub_plex_rss_error(e, secret_url))?;
                (true, PLEX_RSS_ALLOWED_HOSTS)
            };

        #[cfg(not(test))]
        let (require_https, allowed_hosts): (bool, &[&str]) = {
            let _ =
                validate_plex_rss_url(raw_url).map_err(|e| scrub_plex_rss_error(e, secret_url))?;
            (true, PLEX_RSS_ALLOWED_HOSTS)
        };

        let bytes = fetch_feed_bytes(
            &self.http,
            &self.resilience,
            raw_url,
            FeedFetchOptions {
                provider_label: "plex_rss",
                rate_limit_rps: PLEX_RSS_RATE_LIMIT_RPS,
                accept: "application/rss+xml, application/xml, text/xml;q=0.9",
                require_https,
                allowed_hosts,
                auth_header: None,
                max_bytes: MAX_IMPORT_LIST_RESPONSE_BYTES,
            },
        )
        .await
        .map_err(|e| scrub_plex_rss_error(e, secret_url))?;

        let xml = String::from_utf8(bytes)
            .map_err(|_| anyhow::anyhow!("Plex Watchlist RSS feed was not valid UTF-8"))?;
        let parsed = parse_feed_xml(
            &xml,
            RssParseOptions {
                default_media_type: MediaType::Movie,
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
impl ImportListProvider for PlexImportListProvider {
    fn provider_type(&self) -> ImportListProviderType {
        ImportListProviderType::Plex
    }

    async fn fetch_items(&self, max_items: usize) -> Result<ImportListFetchResult> {
        self.config.validate()?;
        let effective_limit = (self.config.limit.clamp(1, 500) as usize).min(max_items.max(1));
        match self.config.mode {
            PlexImportMode::Token => {
                let max_pages = effective_limit.div_ceil(50).clamp(1, 10);
                self.fetch_via_token(effective_limit, max_pages).await
            }
            PlexImportMode::Rss => self.fetch_via_rss(effective_limit).await,
        }
    }

    async fn test_connection(&self) -> Result<()> {
        self.config.validate()?;
        match self.config.mode {
            PlexImportMode::Token => {
                let _ = self.fetch_via_token(5, 1).await?;
                Ok(())
            }
            PlexImportMode::Rss => {
                let _ = self.fetch_via_rss(5).await?;
                Ok(())
            }
        }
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

    #[test]
    fn plex_rss_url_validation_and_plaintext_config_rejection() {
        assert!(validate_plex_rss_url("https://rss.plex.tv/01234567-89ab-cdef-0123-456789abcdef").is_ok());
        assert!(validate_plex_rss_url("http://rss.plex.tv/secret-token").is_err());
        assert!(validate_plex_rss_url("https://rss.plex.tv:8443/secret-token").is_err());
        assert!(validate_plex_rss_url("https://rss.plex.tv/%20%20").is_err());
        assert!(validate_plex_rss_url("https://evil.example/secret-token").is_err());
        assert!(validate_plex_rss_url("https://rss.plex.tv/").is_err());
        let meta_err = validate_plex_rss_url("https://169.254.169.254/latest").unwrap_err();
        assert!(
            is_ssrf_blocked_error(meta_err.as_ref()),
            "Plex RSS metadata URL must preserve SsrfBlockedError: {meta_err}"
        );

        // Non-https scheme error must NOT echo malformed secret as a parsed URL scheme.
        let malformed_err = validate_plex_rss_url("mysecretscheme:token-xyz")
            .unwrap_err()
            .to_string();
        assert!(
            !malformed_err.contains("mysecretscheme"),
            "malformed secret scheme leaked: {malformed_err}"
        );

        // Plaintext secret fields in config_json must be rejected by deny_unknown_fields.
        let bad_cfg = serde_json::json!({ "mode": "rss", "rss_url": "https://rss.plex.tv/secret" });
        assert!(serde_json::from_value::<PlexImportConfig>(bad_cfg).is_err());
        let bad_tok = serde_json::json!({ "mode": "token", "token": "plain-token" });
        assert!(serde_json::from_value::<PlexImportConfig>(bad_tok).is_err());
    }

    #[tokio::test]
    async fn plex_token_mode_reuses_discover_client_and_resolves_missing_guids() {
        let srv = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/library/sections/watchlist/all"))
            .and(header("X-Plex-Token", "plex-tok-secret"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": {
                    "size": 2,
                    "totalSize": 2,
                    "Metadata": [
                        {
                            "ratingKey": "rk_movie",
                            "type": "movie",
                            "title": "Dune",
                            "year": 2021,
                            "Guid": [{ "id": "tmdb://438631" }, { "id": "imdb://tt1160419" }]
                        },
                        {
                            "ratingKey": "rk_show",
                            "type": "show",
                            "title": "Severance",
                            "year": 2022
                        }
                    ]
                }
            })))
            .mount(&srv)
            .await;

        Mock::given(method("GET"))
            .and(path("/library/metadata/rk_show"))
            .and(header("X-Plex-Token", "plex-tok-secret"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": {
                    "Metadata": [{
                        "ratingKey": "rk_show",
                        "Guid": [{ "id": "tmdb://95396" }, { "id": "tvdb://371980" }]
                    }]
                }
            })))
            .mount(&srv)
            .await;

        let provider = PlexImportListProvider::new(
            HttpClientFactory::new_default(),
            HttpResilience::new(),
            PlexImportConfig {
                mode: PlexImportMode::Token,
                limit: 50,
            },
            Some(SecretString::from("plex-tok-secret".to_string())),
            "marquee-cid".to_string(),
        )
        .with_discover_base_url(Some(srv.uri()));

        let items = provider.fetch_items(50).await.unwrap().items;
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].tmdb_id, Some(438631));
        assert_eq!(items[0].imdb_id.as_deref(), Some("tt1160419"));
        assert_eq!(items[1].media_type, MediaType::Series);
        assert_eq!(items[1].tmdb_id, Some(95396));
        assert_eq!(items[1].tvdb_id, Some(371980));
    }

    #[tokio::test]
    async fn plex_rss_mode_parses_guids_handles_429_and_redacts_secret_url_on_error() {
        let srv = MockServer::start().await;

        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_c = attempts.clone();
        Mock::given(method("GET"))
            .and(path("/super-secret-plex-rss-token"))
            .respond_with(move |_req: &wiremock::Request| {
                if attempts_c.fetch_add(1, Ordering::SeqCst) == 0 {
                    ResponseTemplate::new(429).insert_header("Retry-After", "0")
                } else {
                    ResponseTemplate::new(200).set_body_string(
                        r#"<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0" xmlns:media="http://search.yahoo.com/mrss/">
  <channel>
    <title>Plex Watchlist</title>
    <item>
      <title>Inception (2010)</title>
      <guid isPermaLink="false">imdb://tt1375666</guid>
      <category>movie</category>
      <media:thumbnail url="https://metadata-static.plex.tv/inception.jpg"/>
    </item>
    <item>
      <title>Andor (2022)</title>
      <guid isPermaLink="false">tvdb://393199</guid>
      <category>show</category>
    </item>
  </channel>
</rss>"#,
                    )
                }
            })
            .mount(&srv)
            .await;

        Mock::given(method("GET"))
            .and(path("/failing-secret-rss-token"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&srv)
            .await;

        let resilience = HttpResilience::with_retry_delays(
            Duration::from_millis(1),
            Duration::from_millis(50),
            2,
        );
        let provider = PlexImportListProvider::new(
            HttpClientFactory::new_default(),
            resilience.clone(),
            PlexImportConfig {
                mode: PlexImportMode::Rss,
                limit: 50,
            },
            Some(SecretString::from(format!(
                "{}/super-secret-plex-rss-token",
                srv.uri()
            ))),
            "marquee-cid".to_string(),
        )
        .with_rss_test_origin(srv.uri());

        let items = provider.fetch_items(50).await.unwrap().items;
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "Inception");
        assert_eq!(items[0].year, Some(2010));
        assert_eq!(items[0].imdb_id.as_deref(), Some("tt1375666"));
        assert_eq!(
            items[0].poster_url.as_deref(),
            Some("https://metadata-static.plex.tv/inception.jpg")
        );
        assert_eq!(items[1].media_type, MediaType::Series);
        assert_eq!(items[1].tvdb_id, Some(393199));

        // Failure path must NEVER leak the secret RSS token in error messages.
        let failing = PlexImportListProvider::new(
            HttpClientFactory::new_default(),
            resilience,
            PlexImportConfig {
                mode: PlexImportMode::Rss,
                limit: 50,
            },
            Some(SecretString::from(format!(
                "{}/failing-secret-rss-token",
                srv.uri()
            ))),
            "marquee-cid".to_string(),
        )
        .with_rss_test_origin(srv.uri());
        let err = failing.fetch_items(10).await.unwrap_err().to_string();
        assert!(
            !err.contains("failing-secret-rss-token"),
            "Plex RSS token leaked in error: {err}"
        );
    }

    #[tokio::test]
    async fn plex_token_mode_stops_guid_enrichment_on_401_and_sanitizes_http_posters() {
        let srv = MockServer::start().await;
        let meta_calls = Arc::new(AtomicUsize::new(0));
        let meta_calls_c = meta_calls.clone();

        Mock::given(method("GET"))
            .and(path("/library/sections/watchlist/all"))
            .and(header("X-Plex-Token", "trimmed-tok"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "MediaContainer": {
                    "size": 2,
                    "totalSize": 2,
                    "Metadata": [
                        { "ratingKey": "rk1", "type": "movie", "title": "First", "thumb": "http://insecure.example/a.jpg" },
                        { "ratingKey": "rk2", "type": "movie", "title": "Second", "thumb": "https://metadata.plex.tv/b.jpg" }
                    ]
                }
            })))
            .mount(&srv)
            .await;

        Mock::given(method("GET"))
            .and(path("/library/metadata/rk1"))
            .respond_with(move |_req: &wiremock::Request| {
                meta_calls_c.fetch_add(1, Ordering::SeqCst);
                ResponseTemplate::new(401)
            })
            .mount(&srv)
            .await;

        let provider = PlexImportListProvider::new(
            HttpClientFactory::new_default(),
            HttpResilience::new(),
            PlexImportConfig {
                mode: PlexImportMode::Token,
                limit: 10,
            },
            Some(SecretString::from("  trimmed-tok  ".to_string())),
            "marquee-cid".to_string(),
        )
        .with_discover_base_url(Some(srv.uri()));

        let items = provider.fetch_items(10).await.unwrap().items;
        assert_eq!(items.len(), 2);
        assert_eq!(meta_calls.load(Ordering::SeqCst), 1, "401 must halt further GUID lookups");
        assert_eq!(items[0].poster_url, None, "http:// poster must be sanitized away");
        assert_eq!(items[1].poster_url.as_deref(), Some("https://metadata.plex.tv/b.jpg"));
    }
}
