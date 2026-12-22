//! Trakt API v2 client (`api.trakt.tv`) for OAuth Device Flow, lists, charts, and watchlists.
//!
//! Owns `TraktClient`, OAuth device code & token refresh DTOs (`TraktDeviceCode`,
//! `TraktOAuthToken`, `TraktDevicePollResult`), list/chart/user-feed queries, URL target
//! parsing (`parse_trakt_list_url`), and typed `TraktApiError`.
//! Does *not* own import-list provider adaptation (`lists/trakt.rs`) or DB persistence
//! (`marquee-core`).
//!
//! # Protocol Quirks & Invariants
//! - Sends `trakt-api-version: 2`, `trakt-api-key: <client_id>`, and `User-Agent: Marquee/...`
//!   on every request, plus `Authorization: Bearer <access_token>` for OAuth endpoints.
//! - Trakt access tokens expire in 24 hours (March 2025 change) and refreshing rotates the
//!   `refresh_token`; callers must persist rotated tokens immediately outside write tx HTTP.
//! - Never hotlinks Trakt CDN artwork (`poster_url` is omitted so Marquee resolves TMDB art).
//! - Uses pooled `get_or_build_no_redirects`, `HttpResilience` (`2 RPS`), bounded reads, and
//!   strict URL/secret redaction on every error path.

use std::fmt;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use secrecy::{ExposeSecret, SecretString};
use url::Url;

use crate::http::{
    HttpClientFactory, SMALL_MAX_RESPONSE_BYTES, read_limited_bytes, redact_secrets_in_text,
    redact_url_secrets, redact_urls_in_text, validate_base_url,
};
use crate::metadata::send_with_resilience;
use crate::resilience::HttpResilience;

pub const DEFAULT_TRAKT_BASE_URL: &str = "https://api.trakt.tv";
const TRAKT_TIMEOUT: Duration = Duration::from_secs(20);
const TRAKT_USER_AGENT: &str = concat!("Marquee/", env!("CARGO_PKG_VERSION"));


mod dto;
mod feeds;
mod oauth;

pub use self::dto::*;

/// `users/{user}/lists/{slug}`, or `{user}/{slug}`.
pub fn parse_trakt_list_url(raw: &str) -> Result<ParsedTraktListTarget> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("Trakt list target cannot be empty");
    }

    let path_str = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        let parsed = Url::parse(trimmed).context("Invalid Trakt list URL")?;
        let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
        if host != "trakt.tv" && !host.ends_with(".trakt.tv") {
            bail!("URL must point to trakt.tv");
        }
        parsed.path().to_string()
    } else {
        trimmed
            .split(['?', '#'])
            .next()
            .unwrap_or(trimmed)
            .to_string()
    };

    let segs: Vec<&str> = path_str
        .split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();

    let (username, slug) = match segs.as_slice() {
        ["users", user, "lists", slug, ..] => (*user, *slug),
        [user, "lists", slug, ..] => (*user, *slug),
        [user, slug] if *user != "users" && *slug != "watchlist" => (*user, *slug),
        _ => bail!(
            "Unrecognized Trakt list URL '{}'. Expected https://trakt.tv/users/<username>/lists/<list-slug> or <username>/<list-slug>",
            redact_urls_in_text(trimmed)
        ),
    };

    validate_trakt_slug_segment(username, "username")?;
    validate_trakt_slug_segment(slug, "list_slug")?;
    Ok(ParsedTraktListTarget {
        username: username.to_string(),
        list_slug: slug.to_string(),
    })
}

pub fn validate_trakt_slug_segment(seg: &str, field: &str) -> Result<()> {
    let trimmed = seg.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        bail!("Trakt {field} must be between 1 and 128 characters");
    }
    if trimmed == "."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.contains('?')
        || trimmed.contains('#')
    {
        bail!("Trakt {field} contains invalid path characters");
    }
    if trimmed.chars().any(char::is_control) {
        bail!("Trakt {field} contains control characters");
    }
    Ok(())
}

#[derive(Clone)]
pub struct TraktClient {
    pub(super) http: HttpClientFactory,
    pub(super) resilience: HttpResilience,
    pub(super) base_url: String,
    pub(super) client_id: SecretString,
    pub(super) client_secret: Option<SecretString>,
}

impl fmt::Debug for TraktClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TraktClient")
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("client_id", &"[REDACTED]")
            .field(
                "has_client_secret",
                &self
                    .client_secret
                    .as_ref()
                    .is_some_and(|s| !s.expose_secret().trim().is_empty()),
            )
            .finish()
    }
}

impl TraktClient {
    /// Constructs a Trakt API v2 client targeting `base_url` (falling back to
    /// `DEFAULT_TRAKT_BASE_URL` when blank) with SSRF-checked URL validation.
    pub fn new(
        http: HttpClientFactory,
        base_url: &str,
        client_id: SecretString,
        client_secret: Option<SecretString>,
    ) -> Result<Self> {
        let base = validate_base_url(base_url, DEFAULT_TRAKT_BASE_URL)?;
        if client_id.expose_secret().trim().is_empty() {
            bail!("Trakt Client ID cannot be empty");
        }
        let cleaned_secret = client_secret.filter(|s| !s.expose_secret().trim().is_empty());
        Ok(Self {
            http,
            resilience: HttpResilience::new(),
            base_url: base.trim_end_matches('/').to_string(),
            client_id,
            client_secret: cleaned_secret,
        })
    }

    pub fn with_resilience(mut self, resilience: HttpResilience) -> Self {
        self.resilience = resilience;
        self
    }

    pub fn has_client_secret(&self) -> bool {
        self.client_secret.is_some()
    }

    pub(super) fn require_client_secret(&self) -> Result<&str> {
        self.client_secret
            .as_ref()
            .map(|s| s.expose_secret().trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("Trakt Client Secret is required for OAuth"))
    }

    pub(super) fn build_url(&self, path: &str) -> Result<Url> {
        let full = format!("{}{}", self.base_url, path);
        Url::parse(&full).context("Invalid Trakt API URL")
    }

    fn build_url_segments(&self, segments: &[&str]) -> Result<Url> {
        let mut url = Url::parse(&self.base_url).context("Invalid Trakt base URL")?;
        {
            let mut segs = url
                .path_segments_mut()
                .map_err(|_| anyhow::anyhow!("Invalid Trakt base URL"))?;
            for segment in segments {
                segs.push(segment.trim());
            }
        }
        Ok(url)
    }

    pub(super) fn apply_headers(
        &self,
        req: reqwest::RequestBuilder,
        access_token: Option<&str>,
    ) -> reqwest::RequestBuilder {
        let req = req
            .timeout(TRAKT_TIMEOUT)
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .header("trakt-api-version", "2")
            .header("trakt-api-key", self.client_id.expose_secret().trim())
            .header("User-Agent", TRAKT_USER_AGENT);
        match access_token.map(str::trim).filter(|s| !s.is_empty()) {
            Some(tok) => req.bearer_auth(tok),
            None => req,
        }
    }

    pub(super) async fn get_bytes(
        &self,
        url: &Url,
        access_token: Option<&str>,
        max_bytes: usize,
    ) -> Result<(Vec<u8>, Option<u32>)> {
        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await?;
        let res = send_with_resilience(&self.resilience, "trakt", || {
            self.apply_headers(client.get(url.clone()), access_token)
        })
        .await
        .map_err(|e| {
            anyhow::anyhow!(
                "Trakt request failed: {}",
                redact_secrets_in_text(&e.to_string())
            )
        })?;

        let status = res.status();
        let page_count = res
            .headers()
            .get("x-pagination-page-count")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u32>().ok());

        if !status.is_success() {
            let body_snippet = read_limited_bytes(res, 2048)
                .await
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .unwrap_or_default();
            return Err(classify_trakt_status(status, &body_snippet));
        }

        let bytes = read_limited_bytes(res, max_bytes)
            .await
            .context("Failed reading Trakt response body")?;
        Ok((bytes, page_count))
    }

    /// Verifies connectivity and `client_id` validity (and optional OAuth token profile).
    pub async fn test_connection(&self, access_token: Option<&str>) -> Result<TraktTestOutcome> {
        let start = Instant::now();
        if let Some(tok) = access_token.map(str::trim).filter(|s| !s.is_empty()) {
            let profile = self.get_user_settings(tok).await?;
            return Ok(TraktTestOutcome {
                ok: true,
                latency_ms: start.elapsed().as_millis() as u64,
                has_client_secret: self.has_client_secret(),
                username: Some(profile.username),
                vip: profile.vip,
            });
        }
        let mut url = self.build_url("/movies/popular")?;
        url.query_pairs_mut()
            .append_pair("page", "1")
            .append_pair("limit", "1");
        let (bytes, _) = self.get_bytes(&url, None, SMALL_MAX_RESPONSE_BYTES).await?;
        let _: Vec<serde_json::Value> =
            serde_json::from_slice(&bytes).context("Unexpected Trakt API response payload")?;
        Ok(TraktTestOutcome {
            ok: true,
            latency_ms: start.elapsed().as_millis() as u64,
            has_client_secret: self.has_client_secret(),
            username: None,
            vip: false,
        })
    }

}

pub(super) fn classify_trakt_status(status: StatusCode, body_snippet: &str) -> anyhow::Error {
    let clean = redact_secrets_in_text(body_snippet.trim());
    let detail = if clean.is_empty() {
        String::new()
    } else {
        format!(": {}", clean.chars().take(180).collect::<String>())
    };
    let (kind, message) = match status {
        StatusCode::UNAUTHORIZED => (
            TraktApiErrorKind::Unauthorized,
            format!("Trakt rejected credentials (HTTP 401){detail}"),
        ),
        StatusCode::FORBIDDEN => (
            TraktApiErrorKind::Forbidden,
            format!("Trakt denied access — list may be private or OAuth required (HTTP 403){detail}"),
        ),
        StatusCode::NOT_FOUND => (
            TraktApiErrorKind::NotFound,
            format!("Trakt resource not found (HTTP 404){detail}"),
        ),
        StatusCode::TOO_MANY_REQUESTS => (
            TraktApiErrorKind::RateLimited,
            format!("Trakt API rate limit exceeded (HTTP 429){detail}"),
        ),
        _ => (
            TraktApiErrorKind::Http(status.as_u16()),
            format!("Trakt API error HTTP {}{detail}", status.as_u16()),
        ),
    };
    TraktApiError { kind, message }.into()
}


#[cfg(test)]
mod tests {
    use wiremock::matchers::{body_json, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    #[test]
    fn parses_trakt_list_urls_and_rejects_bad_hosts() {
        let p1 = parse_trakt_list_url("https://trakt.tv/users/alice/lists/sci-fi-top").unwrap();
        assert_eq!(p1.username, "alice");
        assert_eq!(p1.list_slug, "sci-fi-top");

        let p2 = parse_trakt_list_url("users/bob/lists/anime-2026?sort=rank,asc").unwrap();
        assert_eq!(p2.username, "bob");
        assert_eq!(p2.list_slug, "anime-2026");

        let p3 = parse_trakt_list_url("carol/favorites").unwrap();
        assert_eq!(p3.username, "carol");
        assert_eq!(p3.list_slug, "favorites");

        assert!(parse_trakt_list_url("https://evil.example/users/a/lists/b").is_err());
        assert!(parse_trakt_list_url("alice/watchlist").is_err());
    }

    #[tokio::test]
    async fn device_auth_start_poll_and_token_refresh_roundtrip() {
        let srv = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/oauth/device/code"))
            .and(header("trakt-api-version", "2"))
            .and(header("trakt-api-key", "cid-123"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "device_code": "dev-abc",
                "user_code": "WXYZ-1234",
                "verification_url": "https://trakt.tv/activate",
                "expires_in": 600,
                "interval": 5
            })))
            .mount(&srv)
            .await;

        Mock::given(method("POST"))
            .and(path("/oauth/device/token"))
            .and(body_json(serde_json::json!({
                "code": "dev-pending",
                "client_id": "cid-123",
                "client_secret": "sec-456"
            })))
            .respond_with(ResponseTemplate::new(400))
            .mount(&srv)
            .await;

        Mock::given(method("POST"))
            .and(path("/oauth/device/token"))
            .and(body_json(serde_json::json!({
                "code": "dev-abc",
                "client_id": "cid-123",
                "client_secret": "sec-456"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "tok-1",
                "token_type": "bearer",
                "expires_in": 86400,
                "refresh_token": "ref-1",
                "scope": "public",
                "created_at": 1_700_000_000i64
            })))
            .mount(&srv)
            .await;

        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "tok-2",
                "token_type": "bearer",
                "expires_in": 86400,
                "refresh_token": "ref-2",
                "created_at": chrono::Utc::now().timestamp()
            })))
            .mount(&srv)
            .await;

        let client = TraktClient::new(
            HttpClientFactory::new_default(),
            &srv.uri(),
            SecretString::from("cid-123".to_string()),
            Some(SecretString::from("sec-456".to_string())),
        )
        .unwrap();

        let code = client.start_device_auth().await.unwrap();
        assert_eq!(code.user_code, "WXYZ-1234");
        assert_eq!(code.device_code, "dev-abc");

        let pending = client.poll_device_token("dev-pending").await.unwrap();
        assert!(matches!(pending, TraktDevicePollResult::Pending));

        let authed = client.poll_device_token("dev-abc").await.unwrap();
        let TraktDevicePollResult::Authorized(tok) = authed else {
            panic!("expected authorized token");
        };
        assert_eq!(tok.access_token, "tok-1");
        assert_eq!(tok.refresh_token, "ref-1");
        assert!(tok.needs_refresh(300));

        let refreshed = client.refresh_access_token(&tok.refresh_token).await.unwrap();
        assert_eq!(refreshed.access_token, "tok-2");
        assert_eq!(refreshed.refresh_token, "ref-2");
        assert!(!refreshed.needs_refresh(300));
    }

    #[tokio::test]
    async fn fetch_chart_applies_filters_and_classifies_unauthorized() {
        let srv = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/movies/trending"))
            .and(header("trakt-api-version", "2"))
            .and(header("trakt-api-key", "cid-123"))
            .and(query_param("extended", "full"))
            .and(query_param("genres", "action,sci-fi"))
            .and(query_param("years", "2020-2026"))
            .and(query_param("ratings", "75-100"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("x-pagination-page-count", "3")
                    .set_body_json(serde_json::json!([
                        {
                            "watchers": 420,
                            "movie": {
                                "title": "Dune: Part Two",
                                "year": 2024,
                                "ids": { "trakt": 1, "tmdb": 693134, "imdb": "tt15239678" },
                                "overview": "Paul Atreides unites with the Fremen.",
                                "rating": 8.4
                            }
                        }
                    ])),
            )
            .mount(&srv)
            .await;

        Mock::given(method("GET"))
            .and(path("/users/settings"))
            .respond_with(ResponseTemplate::new(401).set_body_string("invalid token"))
            .mount(&srv)
            .await;

        let client = TraktClient::new(
            HttpClientFactory::new_default(),
            &srv.uri(),
            SecretString::from("cid-123".to_string()),
            None,
        )
        .unwrap();

        let page = client
            .fetch_chart(
                TraktMediaKind::Movie,
                TraktChartType::Trending,
                None,
                &TraktQueryFilters {
                    genres: Some("Action, Sci-Fi".to_string()),
                    years: Some("2020-2026".to_string()),
                    rating: Some("75".to_string()),
                    ..Default::default()
                },
                1,
                50,
            )
            .await
            .unwrap();
        assert_eq!(page.page_count, Some(3));
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].tmdb_id, Some(693134));
        assert_eq!(page.items[0].score, Some(84.0));

        let err = client.get_user_settings("bad-token").await.unwrap_err();
        let api_err = err.downcast_ref::<TraktApiError>().unwrap();
        assert!(api_err.is_unauthorized());
    }

    #[tokio::test]
    async fn sync_watchlist_uses_root_path_and_skips_season_and_episode_entries() {
        let srv = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/sync/watchlist"))
            .and(query_param("extended", "full"))
            .and(header("authorization", "Bearer tok-wl"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("x-pagination-page-count", "1")
                    .set_body_json(serde_json::json!([
                        {
                            "rank": 1,
                            "type": "movie",
                            "movie": { "title": "Arrival", "year": 2016, "ids": { "tmdb": 329865 } }
                        },
                        {
                            "rank": 2,
                            "type": "season",
                            "season": { "number": 1 },
                            "show": { "title": "Andor", "year": 2022, "ids": { "tmdb": 83867 } }
                        },
                        {
                            "rank": 3,
                            "type": "episode",
                            "episode": { "season": 1, "number": 1 },
                            "show": { "title": "Shogun", "year": 2024, "ids": { "tmdb": 126308 } }
                        },
                        {
                            "rank": 4,
                            "type": "show",
                            "show": { "title": "Silo", "year": 2023, "ids": { "tmdb": 125988 } }
                        }
                    ])),
            )
            .mount(&srv)
            .await;

        Mock::given(method("GET"))
            .and(path("/sync/watched/shows"))
            .and(query_param("extended", "noseasons"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "plays": 12,
                    "show": { "title": "Silo", "year": 2023, "ids": { "tmdb": 125988 } }
                }
            ])))
            .mount(&srv)
            .await;

        let client = TraktClient::new(
            HttpClientFactory::new_default(),
            &srv.uri(),
            SecretString::from("cid-123".to_string()),
            Some(SecretString::from("sec-456".to_string())),
        )
        .unwrap();

        let wl = client
            .fetch_sync_watchlist("tok-wl", None, 1, 100)
            .await
            .unwrap();
        assert_eq!(wl.raw_count, 4);
        assert_eq!(wl.items.len(), 2);
        assert_eq!(wl.items[0].tmdb_id, Some(329865));
        assert_eq!(wl.items[1].tmdb_id, Some(125988));

        let watched = client
            .fetch_user_feed(
                TraktUserFeed::Watched,
                None,
                TraktMediaKind::Show,
                Some("tok-wl"),
                1,
                50,
            )
            .await
            .unwrap();
        assert_eq!(watched.items.len(), 1);
        assert_eq!(watched.items[0].tmdb_id, Some(125988));
    }

    #[tokio::test]
    async fn device_poll_statuses_redaction_and_slug_validation() {
        let srv = MockServer::start().await;

        for (code, status) in [
            ("c-404", 404u16),
            ("c-409", 409),
            ("c-410", 410),
            ("c-418", 418),
            ("c-429", 429),
        ] {
            Mock::given(method("POST"))
                .and(path("/oauth/device/token"))
                .and(body_json(serde_json::json!({
                    "code": code,
                    "client_id": "cid-123",
                    "client_secret": "sec-456"
                })))
                .respond_with(ResponseTemplate::new(status))
                .mount(&srv)
                .await;
        }

        Mock::given(method("GET"))
            .and(path("/users/settings"))
            .respond_with(
                ResponseTemplate::new(403)
                    .set_body_string("denied Bearer super-secret-tok client_secret=shh-999"),
            )
            .mount(&srv)
            .await;

        let client = TraktClient::new(
            HttpClientFactory::new_default(),
            &srv.uri(),
            SecretString::from("cid-123".to_string()),
            Some(SecretString::from("sec-456".to_string())),
        )
        .unwrap();

        assert!(matches!(
            client.poll_device_token("c-404").await.unwrap(),
            TraktDevicePollResult::NotFound
        ));
        assert!(matches!(
            client.poll_device_token("c-409").await.unwrap(),
            TraktDevicePollResult::AlreadyUsed
        ));
        assert!(matches!(
            client.poll_device_token("c-410").await.unwrap(),
            TraktDevicePollResult::Expired
        ));
        assert!(matches!(
            client.poll_device_token("c-418").await.unwrap(),
            TraktDevicePollResult::Denied
        ));
        assert!(matches!(
            client.poll_device_token("c-429").await.unwrap(),
            TraktDevicePollResult::SlowDown
        ));

        let err = client.get_user_settings("tok").await.unwrap_err().to_string();
        assert!(!err.contains("super-secret-tok"));
        assert!(!err.contains("shh-999"));

        let dev_debug = format!(
            "{:?}",
            TraktDeviceCode {
                device_code: "very-secret-device-code".to_string(),
                user_code: "ABCD-1234".to_string(),
                verification_url: "https://trakt.tv/activate".to_string(),
                expires_in: 600,
                interval: 5,
            }
        );
        assert!(!dev_debug.contains("very-secret-device-code"));
        assert!(dev_debug.contains("[REDACTED]"));

        assert!(validate_trakt_slug_segment(".", "username").is_err());
        assert!(validate_trakt_slug_segment("..", "username").is_err());
    }
}
